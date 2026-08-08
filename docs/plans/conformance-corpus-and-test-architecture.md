# Conformance corpus and test architecture

Status: active.

## Purpose

This plan owns two things the workspace does not have: a conformance oracle that
finds parity gaps nobody thought to look for, and a test architecture in which
each tier answers one stated question inside a stated budget.

The [parity register](../reference/otp-parity-gaps.md) stays authoritative for
what diverges and the [parity closure plan](otp-parity-closure.md) for its
sequencing; findings from here feed both. ADR 0008 owns oracle curation, the
erly version-stamp design owns the toolchain manifest, and
[testing experience](../design/testing/testing-experience.md) owns the
*user-facing* testing capability — this plan owns the project's own harness.

## Outcome

Finding a parity gap no longer depends on someone suspecting it. No test can
resolve an engine implicitly or compare DREAM against itself. A toolchain pin
bump cannot desynchronise the corpus, the tools, or the docs. Each tier states
its question and meets a recorded budget.

## Why now

DREAM's parity evidence is entirely hand-authored, so the register can only hold
gaps someone already suspected. Upstream ships the corpus that *defines* correct
behaviour, and DREAM already runs it: one unmodified OTP suite produced four
unregistered findings in about twenty minutes.

`lists_SUITE.erl`, unmodified, compiled with the pinned `erlc`, needing one
upstream support module, under plain `ct:run_test/1`: **C BEAM 77 ok / 1 failed**
against **DREAM 74 ok / 4 failed**. 843 suites exist upstream, and the ones aimed
at open register rows are large — `socket_SUITE` alone is 15,780 lines against
the biggest open row. This supersedes the parity plan's standing method item:
those suites *are* the option-and-key-level sweep it describes, written by people
who know the surface.

Two structural problems block consuming that. The first is engine identity.
Discovery falls back to whatever `erl` is on `PATH` and enforced no version at
all, and nothing asserted that a differential's reference side was the C BEAM —
while DREAM itself ships `erl`, `erlc`, `escript`, `elixir`, `mix`, and `ct_run`
entries under those exact names and deliberately front-loads its own link
directory on `PATH` for Mix. Eleven test sites spawned an engine by bare name,
several of them explicitly labelled oracles, including one comparing
`compile:forms/2` output byte-for-byte. The failure mode is a green differential
that compared DREAM against itself and proved nothing.

The second is the sweep: a flat 38-stage list where two stages are 51% of
2,153s, five mutually-independent worked examples run in series, and the
four-second integrity checks run last.

## Ordering principle

Prove the harness before trusting what it reports. Identity precedes acquisition,
acquisition precedes the tier, and the tier's real shape precedes designing
budgets around it. A projection is not a measurement and is labelled as such.

## Packages

### Toolchain identity

- [x] Enforce the pinned release in discovery, failing loudly, and distinguish
      *absent* (skippable) from *wrong* or *DREAM-resolved-as-OTP* (never
      skippable). Diffing against a different OTP is worse than not diffing.
- [x] Give the resolver an `emu_flavor` identity proof for oracle use. C BEAM
      answers `jit`, DREAM answers `emu`.
- [x] Add `cargo xtask check-toolchain-resolution` rejecting bare-name engine
      spawns, modelled on the existing `check-shim-callers` and
      `check-process-exit-callers` whitelists, and wire it into `just gate`.
      Its allowlist holds only legitimate ambient-resolution sites — production
      tooling and the one test that asserts DREAM's *own* shim dispatches by
      bare name — never a migration backlog.
- [x] Route every remaining test-side engine spawn through the resolver.
- [ ] Unify the two test support modules — **low value, assessed rather than
      assumed**. `crates/dreamvm/tests/support/mod.rs` is a five-function
      toolchain wrapper; `crates/dreamvm-cli/tests/support/mod.rs` is a much
      richer harness (temp dirs, `dream_bin`, escript runners, PATH
      composition). They overlap on `otp_root` / `elixir_root` / `ebin_dirs`
      only, and both already delegate to `dreamvm-test-toolchain`, so there is
      no correctness hazard left after the identity work — `check-toolchain-resolution`
      enforces the part that mattered. Unifying means moving the richer helpers
      into a shared crate and updating the imports of roughly 47 test files,
      which is a large mechanical change for four duplicated functions. Do it
      when something else needs that shared crate, not for its own sake.

### Corpus coordinates in the toolchain manifest

- [x] Introduce dreamvm's `otp-matrix.toml` mirroring erly's `[canonical]`,
      closing the backlog's version-stamp-tooling entry rather than adding a
      parallel manifest beside it.
- [x] Carry corpus coordinates as `[canonical.corpus.<project>]` with repo,
      resolved commit, and sparse paths — and **no hand-authored version
      literal**. The tag derives from `[canonical]` by a per-project rule, so a
      bump stays one edit and cannot reintroduce the drift class the matrix
      exists to kill.
- [x] Extend `version_stamps.rs` with the agreement rules. Both `tag` and
      `commit` are written by refresh, never by hand, and the gate re-derives
      the rule and compares the recorded tag. Checking only that a tag
      *contains* the pinned version does **not** work: the derived tag tracks a
      bump while the recorded commit does not, so a coordinated bump would pair
      new tools with an old corpus and pass.
- [x] Acquire by `git init` + blobless shallow fetch of the recorded commit +
      cone sparse-checkout, cached under the Cargo target directory. Measured
      cold: OTP 3.4s / 40M / 89 stdlib + 64 kernel suites, Elixir 1.6s / 6.7M /
      191 test files; warm 0.2s.
- [x] Add corpus re-resolution and baseline regeneration as `regen-canonical`
      stages, so a bump stays one command. Refresh runs before the baselines
      (which record against whatever commit it lands) and before
      `check-version-stamps` (which fails on a tag that no longer derives from
      the pin). The suite list is read from the committed baselines themselves
      rather than carried separately — a second roster is a second place to
      forget a suite, and that failure is silent.

The peer rows already in the manifest can each carry a corpus table when the
deferred matrix tier lands, so running an older OTP's own suites needs no new
mechanism.

### OTP corpus tier

- [x] Runner emitting **per-case** verdicts (`cargo xtask corpus run|regen`).
      Never whole-suite pass/fail: one known divergence would hide fifty real
      ones. It reports both directions — a regression, and a case that started
      passing, which means a register row can close.
- [x] Record the baseline from pinned OTP and commit it, following the oracle
      conventions in `crates/xtask/src/oracle/`. Routine runs then boot only
      DREAM, removing the oracle boot and the fixture compile from the loop.
- [x] Classify every baselined non-pass by register taxonomy. An ADDRESS entry
      unchanged across a pin bump is a review trigger — otherwise the baseline
      becomes where parity bugs retire.
- [x] Bring the tier's cost into range. `lists_SUITE` took minutes on DREAM for
      one reason — `subtract` measured 224s against C BEAM's 1.9s — and the
      cause was entirely inside the `--` BIF (a scan plus an O(n) `Vec::remove`
      per hit where OTP switches to a set above a threshold). Fixed there; the
      suite now runs in 1m26s. A per-suite budget still belongs in the tier
      restructure, but it is no longer masking one known-slow case.
- [x] Make `file:copy/2,3` resolve an embedded-archive source. The `priv`
      trees were already packed — the real defect was narrower and worse: the
      bare-filename copy path opens its source with a raw `File::open`, so it
      answered `enoent` for a path that `file:open`, `file:read_file`, and
      `filelib:is_regular` all resolve. `ct_logs` copies four `priv` assets
      before it will start, which is why `ct:run_test/1` could not run on a
      self-contained executable at all.
- [x] Add the `snifs` system-info key. It gates every OTP suite's `error_info`
      testing, not just the one that surfaced it.
- [x] Land the `lists_SUITE` findings as register rows: the merge-path term
      sharing gap, the absent literal-pool sharing, the doctest execution gap,
      and the 33 BIF `error_info` mismatches. The compatibility matrix row that
      called `ct_peer` and `ct_master` unparity is corrected; both are
      differential-locked.

### Tier restructure

- [x] Name the tiers and report each one's question and elapsed time, so "what
      did this prove?" has an answer short of reading all 38 stages.
- [x] Run integrity first, and give it its own entry point (`just integrity`,
      **measured 4.8s**). It ran last, which made a broken doc link a
      half-hour discovery. It earned that immediately: the first run of the new
      tier caught a cross-repo doc reference in `otp-matrix.toml` that had been
      committed two commits earlier.
- [x] Make `just gate` depend on the integrity tier rather than repeating its
      twelve checks, so the two cannot drift.
- [ ] Give each distinct feature resolution its own target subdirectory. The
      sweep is serial because concurrent cargo invocations contend on the shared
      target-dir lock, and those stages also thrash each other's incremental
      cache. **Deferred deliberately**: this is the invasive half, it touches a
      surface another in-flight program also builds against, and the projected
      win is unproven. Measure the restructured sweep first.
- [ ] Measure the restructured sweep against the 2,153s baseline before
      claiming any improvement.

The single largest stage rebuilds a NIF against stock BEAM every run for a result
that is deterministic per pin; it is a recorded-oracle candidate once the tier
exists.

### Elixir corpus

- [x] Same acquisition against the Elixir test paths, driven through ExUnit
      rather than Common Test. `ExUnit.configure(trace: true)` is what makes a
      per-case baseline possible at all — the default output is a row of dots,
      which is the suite-level tally this tier exists to refuse.
- [x] **Gleam: not an `otp-matrix.toml` question at all.** Resolved by a
      structural correction rather than by the cost argument this entry
      originally carried. `[canonical]` pins the *toolchain*, and the corpora
      under it are the toolchain's own test suites — `OTP-29.0.5`'s suites test
      `OTP-29.0.5`, so their tags derive from the pin because they are the same
      artifact. `gleam_stdlib`, like Phoenix, Ecto, and Rustler, is a different
      kind of object: an ecosystem package expected to run unchanged across a
      *range* of releases. That range is the package's published contract, not
      drift to be eliminated, and filing it under `[canonical]` would encode
      "this package belongs to OTP 29.0.5", which is false.

      The earlier reasoning here was wrong at the root, and the way it was
      wrong is worth keeping: it treated "independently versioned" as
      disqualifying, which is inconsistent with what this repo already does.
      Three committed `mix.lock` files pin 17 Hex packages by exact version and
      content hash, `scripts/seed-hex-fixtures.sh` seeds them offline, and a
      preflight prerequisite fails when one is absent. The manifest's real
      invariant was never "one version axis" but *no orphan version literal
      that nothing prompts anyone to bump*. An ecosystem entry satisfies it by
      naming an in-tree anchor.

      Ecosystem corpora are therefore in scope, in their own manifest with
      their own rules. See [conformance corpus
      breadth](conformance-corpus-breadth.md), which owns that work.

### Multi-VM harness

- [x] Enumerate what is genuinely per-VM against what is process-global. The
      atom table is owned per VM — `Scheduler::new` takes an `AtomTable` — but
      that is not the whole answer. `dreamvm-atom-table` records the decisive
      part itself: *"The process-global packed index is canonical
      representation, not this VM's table position."* So the packed index space
      is shared across every VM in the process while only `admission_order` is
      VM-local.
- [x] **Decision: do not build the harness now.** Three reasons, in order of
      weight.

      The packed index being process-global is exactly the coupling that
      matters. The map-ordering defect fixed this cycle was intern-index
      dependent, so a test that observes atom order could see a result that
      depends on what a *different* VM in the same binary interned first —
      a failure mode that reproduces only under a particular test ordering,
      which is the worst kind to own in a conformance harness.

      Second, this substrate is being actively re-plumbed by the runtime
      architecture program. Prototyping against term representation, process
      residency, and scheduler ownership while those contracts are mid-flight
      buys an answer about a layout that is about to change.

      Third, the win is the smaller one. The corpus tier already removed the
      oracle boot and the fixture compile by recording verdicts; VM-per-test
      would additionally save the ~215ms DREAM spawn, at the cost of the
      per-binary crash isolation nextest currently provides for free.

      Reopen when the runtime contracts settle, and start from the landed
      `dreamvm_test::TestCluster` wrapper over `LocalCluster` rather than fresh
      substrate — verifying its per-test-VM-ownership claim against the packed
      index question above.

## Completion gates

Each closed package is proven by running it, not by inspection. The corpus tier
closes when it runs from a cold cache on a machine with the corpus absent, every
non-pass classified, and regenerates byte-identically on an unchanged pin. The
identity package closes when pointing the oracle at a DREAM shim fails loudly
rather than passing. The tier restructure closes on recorded measurements against
the current baseline. The program completes when one full preflight passes on the
merged result.
