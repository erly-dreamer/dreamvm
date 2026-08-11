# Conformance corpus breadth

Status: active.

## Purpose

The [conformance corpus tier](conformance-corpus-and-test-architecture.md) built
the mechanism and proved it works. This plan owns the consequence: running
everything feasible rather than a token subset, saying publicly which APIs DREAM
supports and which it does not and why, and reaching the ecosystem packages that
decide whether real code has a good time on DREAM.

The [parity register](../reference/otp-parity-gaps.md) stays authoritative for
what each deviation *is*; this plan feeds it and makes its residual measurable.

## Outcome

"How far along is DREAM?" has a generated answer per language rather than a
hand-authored belief. A prospective user can read which APIs are supported,
which are not, and why not — sourced from upstream's own suites rather than from
what someone thought to claim. Divergence that only appears under DREAM is
treated as a DREAM defect and found before a user finds it.

## Why now

The tier runs **two** suites. It has 153 OTP suites and 191 Elixir test files
already materialized in its cache, and 104 more OTP suites one manifest edit
away. The binding constraint is not policy, acquisition, or versioning — it is
`locate_suite`'s hardcoded `for app in ["stdlib", "kernel"]`, which makes
`erts/emulator/test` structurally unreachable.

That directory is the emulator's own test suite: the people who define the
behaviour DREAM reimplements, testing the thing DREAM reimplements. Two of its
suites, run by hand against the existing recipe with no code changes, produced
**nine divergences** — against four for the `lists_SUITE` run that justified
building the tier at all:

| Suite | C BEAM 29.0.5 | DREAM | Divergences |
|---|---|---|---|
| `bs_construct_SUITE` | 30 ok / 0 failed / 1 skipped | 24 ok / 6 failed / 1 skipped | 6 |
| `num_bif_SUITE` | 10 ok / 0 failed | 7 ok / 3 failed | 3 |

Two are already traced. `erts_debug:unaligned_bitstring/2` is missing on DREAM —
OTP answers `<<"12">>`, DREAM exits — and causes two of the three `num_bif`
failures. `num_bif_SUITE:t_float_to_string` fails with reason **`rust_panic`**,
a Rust panic surfacing as a BEAM exception out of
`rand:uniform() * math:pow(10, 50*rand:normal())`. It did not reproduce in a
3,000-draw probe, so it is a rare-input path — the class hand-written tests
never find, and a `resilience.md` violation rather than a parity row.

These were measured against a binary that may not match committed main. They are
directional until re-run through `cargo xtask corpus`.

## Ordering principle

Consume what is already reachable before acquiring more; acquire what needs no
new mechanism before what does. Land the schema changes that get harder with
scale *before* scaling. A projection is not a measurement and is labelled as
such.

## Packages

### Schema and containment, before any widening

These get materially more expensive to retrofit once hundreds of baselines
exist, which is the whole reason they lead.

- [x] **Suite-level classification.** Per-case classification is reviewable at
      four divergences and unenforceable at two thousand: the realistic failure
      is someone bulk-stamping `OUT-OF-DOMAIN` to unblock CI, which converts the
      tier's one discipline into a rubber stamp. A whole suite marked
      OUT-OF-DOMAIN with one reason (`driver_SUITE`: ADR 0025) costs one human
      decision, and per-case classification then applies only inside on-target
      suites.

      Two top-level keys, `suite_classification` and a mandatory
      `suite_classification_note`, carried across a re-record beside the
      per-case notes. The note is mandatory because the escape is deliberately
      coarse: it removes the *whole* suite from per-case review, so applying it
      to a suite that is mostly on target hides real gaps in the same breath,
      and the file has to say which boundary makes that trade correct.
- [x] **`UNCLASSIFIED` fails `just integrity`.**
      `cargo xtask check-corpus-classification` fails on any divergence still
      carrying the placeholder a re-record writes, and on any classification
      outside the register's taxonomy — a private vocabulary in the baselines
      cannot be audited against the register, which is the point of classifying
      at all.
- [x] **Per-suite wall budget, recorded and enforced.** `lists_SUITE` took
      minutes on DREAM because of one BIF at 115×. Sixty-nine more suites will
      contain more of those, and some will look like hangs. nextest's
      slow-timeout does not apply here — the corpus is an xtask, not a test
      binary — so an unbounded run is the tier's first bad day.

### Reach what is already on disk

- [~] **Baseline the cached-but-unrun suites**, cheapest first. **41 of 268 OTP
      suites baselined**, up from 2. `file_SUITE` and `code_SUITE` turned out
      NOT to be cheap: both live in `lib/kernel/test` and need peer nodes, so
      they wait on the distribution-capable runner. `string_SUITE` was
      reachable and is now clean. Two suites in this set are timing-marginal
      rather than wrong (see Known blockers).
- [~] Same for the Elixir test files: **170 of 198 baselined**, 28 without one.
- [~] Ecosystem: **1 of 62 Phoenix files baselined**, 61 without one.

`cargo xtask corpus-coverage --check` is the live count; it runs last in
`just integrity` and is expected to fail until every suite has a baseline, so
read it rather than trusting the numbers written here.

### Widen the OTP paths

- [x] **Add `erts/emulator/test` and `erts/test` to
      `[canonical.corpus.otp].paths`.** No new runner, no new parser, no new
      version axis — the tag already derives from the pin. Budget half a day,
      not one line: `locate_suite` hardcodes `lib/{stdlib,kernel}/test`, and
      `copy_suite_inputs` copies sibling helpers whose stem ends `_lib`, a
      heuristic fitted to `lists_SUITE`'s `error_info_lib`. In erts the helpers
      are `erts_test_utils.erl` (needed by 31 suites) and `trace_sessions.erl`
      (13). Copy every sibling `.erl` that is not a `_SUITE`.
- [ ] **Probe `ts_install_cth` against one C-data suite before widening.** It
      calls `ts_lib:make_non_erlang(DataDir, Variables)`, which attempts to
      *make* a data directory's C parts. 16 on-target erts suites have C data,
      and whether that attempt fails cleanly, hangs, or poisons
      `init_per_suite` is unverified on either engine. `binary_SUITE` is the
      cheapest probe. If it hangs, the widening's first run looks like a broken
      harness rather than a finding.
- [ ] Then `lib/compiler/test` (49 suites). DREAM does not own the compiler, it
      *runs* it, so these are the largest available bytecode-execution workload
      and every failure is a DREAM failure by construction — no package-logic
      confound at all.

The erts triage, verified against the pinned commit: **19** hard OUT-OF-DOMAIN
by construction (`driver`, `nif`, `dirty_nif`, `trace_nif`, `ddll`,
`erl_drv_thread`, `async_ports`, `alloc`, `mtx`, `lcnt`, `dump`, `jit`, `lttng`,
`estone`, `pseudoknot`, `smoke_test`, and `a`/`z`/`hello` which are CT ordering
helpers); **69** pure Erlang with no `_data` C at all, runnable today; **14**
mixed, which per-case verdicts contain because the C helper loads per case
rather than in `init_per_suite`; **2** ambiguous. So 83 suites yield signal in
whole or in part.

### Generated status documents

- [x] **`cargo xtask corpus status` emits
      `docs/reference/conformance/<corpus>.md`** from the committed
      baselines, with a staleness check in the integrity tier. Hand-maintained
      status documents rot within two pin bumps — this project's own pitfall
      list names that failure mode — and the baselines already carry the
      verdicts and the classifications the document needs.
- [ ] **Feed the user-facing compatibility matrix from the same data.** 86% of
      `lists_SUITE`'s case names are literally a `lists` export (91% excluding
      CT scaffolding), so the corpus yields near-per-function support statements
      for free. The classification is what makes it publishable: OUT-OF-DOMAIN
      renders as "DREAM does not do C-NIF ABI, by design, ADR 0025" — something
      a user can plan around — where a bare `failed` reads as worse than the
      current hand-authored doc. Granularity varies by suite: suites naming
      cases after ticket numbers (`otp_6606`) will only ever support
      module-level claims, so generate what is derivable and leave the rest
      hand-written.

### Ecosystem packages

**Landed.** `ecosystem-matrix.toml` plus `crates/xtask/src/ecosystem.rs`, driven
by `just ecosystem` — explicitly triggered, never in `gate` or `preflight`.
Adding a package is one manifest entry when its `runner` already exists; the
acquisition is shared with the corpus tier (`materialize_repo`) rather than
copied.

Each entry names an `anchor`: the in-tree file whose version its tag must agree
with. `check-ecosystem-anchors` runs in the integrity tier and fails loudly when
they drift, naming both sides — verified by bumping the shim's version and
watching it fail, then restoring it. That is what keeps a pin from being an
orphan literal nobody is ever prompted to bump.

- [x] **Rustler first.** `rustler_tests`, anchored to
      `crates/dreamvm-rustler-shim/Cargo.toml`'s `package.version` through
      `rustler-{version}`, so a shim bump moves the corpus with it.

      The first run produced a result worth more than a pass would have been.
      Both engines fail identically:

      ```text
      error: the package 'rustler_test' does not contain this feature:
             nif_version_2_18
      ```

      OTP 29 raised the NIF version to 2.18 and rustler 0.37.4 knows up to 2.17,
      so the package's declared `otp = ">= 24"` is optimistic at the top end.
      Failing symmetrically is the two-engine run doing its job: upstream
      version skew, recorded once in `observed`, no DREAM investigation opened.
      It resolves when the shim tracks a rustler release that knows 2.18.

      Getting there also mapped what a Mix-plus-cargo package needs from the
      sparse checkout: every top-level root the upstream *cargo workspace* lists
      as a member, because `cargo metadata` reads the whole member list and a
      missing sibling fails the build before any test runs.

- [ ] **`gleam-lang/otp` before `gleam-lang/stdlib`.** `gleam_otp` wraps the
      BEAM's own process primitives — actors, supervisors, monitors, selective
      receive — so its tests assert *VM* behaviour rather than data-structure
      semantics. Under the "a package's suite is a good VM oracle exactly when
      the package's core function is a VM boundary" test, it clears the bar
      `gleam_stdlib` only partly clears. Needs a `gleeunit` runner.
- [ ] **`gleam-lang/stdlib`.** Do the backlog's `examples/gleam-interop`
      dependency fix first: a stdlib the example cannot link is a corpus that
      will not run.
- [~] **Phoenix.** 73 `_test.exs`; its `test_helper.exs` starts `plug_cowboy`,
      an HTTP stack DREAM has never run — the acceptance app is
      Bandit/thousand_island. The strongest adoption-readiness argument of any
      candidate.

      **17 of 62 baselined, 281 cases, zero divergences.** Routing, verified
      routes, presence, tokens, the socket transport and both JSON
      serialisers, and `Phoenix.ConnTest` all run identically on both engines.
      That is the adoption argument stated as a measurement rather than a
      hope.

      The remaining 45 were held up by a cost that turned out not to exist,
      and the reason it was believed is worth keeping. Package suites never
      got a per-suite work directory — only the OTP runner does that — so
      nothing was recompiling per suite. On a warm tree a Phoenix file costs
      about a second on either engine, and the recorded `budget_secs` in the
      17 committed baselines agree: they sit at the 120-second floor, which
      only happens when the timed run was well under it. The twenty-minute
      figure came from ten suites running at once on a busy host, so it
      measured contention and was recorded as a per-suite property.

      What the investigation did find was worse than slow, and is written up
      under "Compiling engine and running engine are two choices" below: the
      two engines were sharing one `_build`, so the recorded DREAM column was
      DREAM *running C BEAM's compiler output*.
- [x] **Ecto: decline the core suite.** Its `test_helper.exs` loads a mock
      adapter; 46 files of query building and changesets, near-zero
      VM-discriminating power. Its real VM surface is `postgrex`, which needs a
      live database — a heavier admission question.

### Compiling engine and running engine are two choices

Running a package suite is two engine choices, not one. Which engine *compiled*
the tree is independent of which one *runs* it, so the tier has four cells:

| compiled by | run by  | what it establishes                          |
| ----------- | ------- | -------------------------------------------- |
| C BEAM      | C BEAM  | the oracle column                             |
| DREAM       | DREAM   | DREAM as a self-consistent engine             |
| C BEAM      | DREAM   | drop-in: DREAM runs what the toolchain built  |
| DREAM       | C BEAM  | drop-in: the toolchain runs what DREAM built  |

The first two are the diagonal — an engine standing on its own. The crossed
pair is the drop-in claim, and it is a real BEAM-compatibility property: a
`.beam` tree built by either engine should run on the other.

The harness used to run both engines in one Mix project against one `_build`.
Nothing invalidated it on an engine switch: Mix decides that from
`{System.version(), :erlang.system_info(:otp_release)}` (`Mix.Dep.ElixirSCM`,
read by `Mix.Tasks.Loadpaths` and `Mix.Dep.Loader`), and both engines report
`{"1.20.3", ~c"29"}`. Measured directly — DREAM run immediately after C BEAM
compiled nothing and left every `.mix/compile.elixir` manifest byte-identical.
So the recorder, which runs C BEAM first, was recording the *crossed* cell in
a column labelled DREAM. DREAM's own compile path was never exercised by this
tier, and a defect in it could not have been seen here.

The default is now the diagonal: `MIX_BUILD_ROOT` gives each engine
`_build/<engine>`, so each compiles what it runs. That is a cost worth paying
rather than a price — compiling a real dependency tree is DREAM behaviour under
test, and no `.beam` fixture reaches it. Measured on Phoenix: DREAM compiles
the project and its 40 dependencies, Erlang deps through `rebar3` included, in
about ten and a half minutes, once per checkout, after which each suite is
about a second.

Reaching the crossed cells is then one parameter, not a new harness: point one
engine's run at the other engine's build root. Worth doing, and unclaimed —
but a single hand-run probe of one cell already paid for the idea.

`Phoenix.Integration.EndpointTest`, compiled by DREAM and run on **C BEAM**,
fails where both diagonal cells do not:

```text
** (ArgumentError) 1st argument: not an exported regular expression
     :re.import({:re_exported_pattern, "", "[^:]:\\d", [:export], ""})
     (phoenix) lib/phoenix/endpoint/supervisor.ex:409: build_url/2
```

`re:compile/2` with `export` is a documented *cross-VM* serialisation: the
tuple exists so a pattern compiled on one node can be rebuilt on another.
C BEAM fills it with a 14-byte header and a 1268-byte encoded blob; DREAM,
not being PCRE2-backed, leaves both empty and carries the source instead, and
its own `re:import/1` recompiles from that source. Self-consistent, so both
diagonal cells pass and nothing in the corpus could see it. C BEAM's
`re:import/1` rejects the term outright, so **a `.beam` DREAM compiled with a
regex literal in it does not load on C BEAM** — `~r"..."` is ordinary Elixir,
so this is not an exotic path. Owned by `crates/dreamvm-bif-erlang/src/re.rs`,
recorded in the backlog, not fixed here.

One probe, one cell, one real drop-in defect: that is the argument for
building the crossed cells out properly.

**A cross-cell test asserts behaviour, never artifact identity.** Two compiles
of the same source may legitimately differ byte for byte — map iteration order
and other traversal-dependent structure are not guaranteed stable — so the
comparison is the suite's per-case verdicts, exactly as the diagonal cells are
compared. A `.beam` hash diff would fail on differences that are not defects.

### Flakiness is a finding, not a filter

An independent review proposed admitting ecosystem suites only after an N-run
stability screen, excluding the noisy ones. **Keep the measurement, invert the
purpose.** Phoenix, Plug, and Cowboy run these suites in CI on every release; if
they were flaky against OTP their authors would be fixing them. So a suite that
is stable on C BEAM across N runs and unstable on DREAM is a **DREAM defect**,
and one in the areas where flakiness is most expensive and least reachable by a
deterministic differential: socket lifecycle, scheduler fairness, timer
accuracy, port handling, process teardown ordering. Treat it as a first-class
finding class.

A suite is excluded only when C BEAM itself is unstable, which for these
packages should be rare and is itself worth recording. The one thing genuinely
ours to prevent is collisions *we* create — parallel harness runs racing for a
port or a temp path — which is a harness property, fixable by isolation.
Residual flakiness after isolation is signal.

## Landed

Harness correctness is done: headers are copied, sibling modules resolve by a
transitive identifier scan rather than a `_lib` naming convention,
`locate_suite` takes its roots from the manifest, and `run_suite` bounds its
child against a budget the baseline records. That last one was not theoretical
— two suites have already exceeded their timetrap under host load.

Ten parity gaps were found and fixed from the harvest: the
`'$handle_undefined_function'/2` hook, `progname`'s shape, `re`'s `dupnames`
(which had been hiding every doctest in every suite), `string:to_float`'s comma
separator and its exponent rollback, and `erts_debug:unaligned_bitstring/2` —
whose absence alone accounted for the three `binref` mismatches in
`binary_module_SUITE`, several `num_bif_SUITE` cases, and every `make_unaligned`
call across the corpus. Then, once the erts paths were reachable: `spawn/1,3`
and friends silently truncating an improper argument list instead of raising
`badarg`, and two defects in `rand:normal/0`'s ziggurat wedge — shifted
lookup tables (which panicked at one index and drew from a subtly wrong
distribution at every other) and a double-applied sign on retries; and `erlang:fun_to_list/1` not quoting
atoms in the external-fun form.

## Every candidate suite has a baseline, or the gate fails

The manifest's `paths` are already wildcards — cone sparse-checkout roots, so a
file upstream adds to `lib/stdlib/test` is fetched with no edit. What is
explicit is the set of suites with a committed baseline, and that is where a new
upstream suite goes unnoticed. On a bump that matters more than it sounds: the
question a bump asks is "does DREAM support this version", new features arrive
in new files, and a suite nobody added answers that question with silence.

- [x] **Fail when a suite in the fetched corpus has no baseline file.** A set
      comparison between the corpus and
      `crates/dreamvm-cli/tests/oracles/corpus/`, both of which already exist:
      `baselined_suites()` enumerates one and a glob enumerates the other.
      Removals count too — a suite disappearing upstream means the version moved
      under us.

There is deliberately no separate inventory, no exclusion list, and no
"pending" state. Earlier drafts of this design had all three. **The baselines
already are the inventory**, and a second bookkeeping artifact is precisely the
thing that goes stale and gets forgotten — the failure this check exists to
prevent, reintroduced as its own mechanism.

The one case that seemed to need a second state is a suite DREAM currently
cannot run: the halt wedge, the slot-budget aborts. It does not. That is data
about the suite, so it belongs in the suite's own baseline with a register
classification, exactly like any other recorded divergence. "DREAM aborts before
the suite completes, ADDRESS, blocked by X" is triaged; leaving the suite out of
the directory is not.

**The up-front cost is runtime, not typing.** Accounting for ~250 suites means
running each on both engines, and suites in this corpus have already been
observed to take minutes, wedge, or abort on a slot budget. The first pass will
surface a batch of harness work rather than an afternoon of annotation.

This is the same defect shape as the `write_baseline` union bug found while
harvesting Elixir: something absent, nothing failing, so nothing drawing
attention. The rule above exists to stop it recurring at the version level.

## Provisioning the property testing tool

The `Unknown` column now names the suites whose oracle skipped, so a suite that
measured nothing no longer reads as a suite that agreed. Thirteen suites sat at
`Unknown` for one reason, and it was a provisioning gap rather than a parity
one: no property-based testing tool was installed.
`ct_property_test:init_tool/1` searches the code path for `eqc`, `proper` and
`triq`, and returns `{skip, "No property testing tool found"}` when it finds
none — so every case over `lists`, `binary`, `queue`, `sets`, `base64`,
`gb_sets`, `calendar`, `ets`, `uri_string`, `array`, `json`, `shell_docs` and
the emulator's own `hash_property_test_SUITE` had never run on either engine.
They were the bulk of the OTP page's `Unknown` column; read the generated page
for the current count rather than a number repeated here.

Randomised differential testing is worth more against a VM under development
than most hand-written cases, and this project has the scars to prove it: the
`rand:normal/0` ziggurat defect drew from a subtly wrong distribution, and the
exact-term-order bug changed `term_to_binary/1`'s bytes for a map. Those are
the class a generator finds and a fixed input list does not.

**PropEr is now provisioned** by `[corpus_tool.proper]` in `otp-matrix.toml`.
The acquisition is the corpus tier's own — `materialize_repo`, a blobless
depth-1 fetch of a pinned commit into the target directory — rather than the
Hex route, for three reasons: a Hex fetch would need a Mix project whose only
purpose is to name the dependency; the Hex tarball ships sources that still
need compiling; and a commit is content-addressed where a Hex version is not.
`rebar3` is deliberately not used to build it: PropEr's `rebar.config` declares
a `covertool` project plugin, so `rebar3 compile` would fetch from Hex and give
the corpus tier a network dependency it otherwise does not have. A plain `erlc`
with `vararg.erl` compiled first — upstream's own `erl_first_files` — is
enough. PropEr is GPL-3.0, which is why it is fetched at test time and never
vendored or linked.

The tool is built once per checkout with the **reference** `erlc`, exactly as
the suites themselves are, so both engines run the same bytecode and the
comparison stays about the engine.

### What running them found

Three DREAM defects, in a strict order — each one had to be fixed before the
next was even reachable, which is the argument for provisioning over
classifying.

1. **The embedded OTP archive packed only `ebin`, `include` and `priv` per
   application.** `ct_property_test:init_tool_extensions/1` puts
   `common_test`'s `proper_ext` on the code path itself, with a `true =` match
   that turns a missing directory into a crash, so every property suite died in
   `init_per_suite` with `{badmatch,{error,bad_directory}}`.
2. **`binary_to_term/1` rejected `ATOM_INTERNAL_REF2` / `ATOM_INTERNAL_REF3`.**
   `ct_proper_ext:existing_atom/0` draws an atom by decoding
   `<<131, 75, Index:24>>` rather than inventing a name, so every property
   using `?CT_SAFE_ANY()` or `?CT_EXISTING_ATOM()` died in the generator —
   140 cases across six suites, all one defect.
3. **`lists:concat/1` rendered a non-ASCII atom as UTF-8 bytes instead of
   codepoints.** This is the one worth the whole exercise: a genuine parity bug
   nobody knew about, found by a randomly generated input and shrunk by PropEr
   to `lists:concat([-2.0, -2, 'ätöm'])`.
   `thing_to_list(X) when is_atom(X)` is `atom_to_list/1`, which yields one
   integer per character; DREAM's native implementation iterated the name's
   UTF-8 bytes, so `lists:concat(['ätöm'])` was `[195,164,116,195,182,109]`
   against OTP's `[228,116,246,109]` — the wrong LENGTH as well as the wrong
   contents. `atom_to_list/1` itself was always right, which is why no
   hand-written test caught it: the bug lived in one arm of one helper, on the
   input class a fixed test list never contains.

That is the case for randomised differential testing stated as a measurement.
`concat_case` is one of 109 cases in one of thirteen suites, and the tier ran
for months without it.

## Known blockers found while harvesting

- **A suite that legitimately defines no cases is now recorded, not skipped.**
  `changelog_test.exs` doctests a markdown file outside the test tree, so
  against this corpus it defines nothing on either engine. It used to produce no
  baseline at all, because a run with no per-test lines was treated as a harness
  error, which conflates a file with no tests against an engine that died before
  printing. ExUnit's own summary separates them, so that is what the runner
  reads. The suite now records zero cases on both engines and is excluded from
  the clean count, since a suite with no cases has no divergences and no
  unknowns and bare arithmetic would file it as perfectly agreeing.
- **RESOLVED: a suite whose helper module lives in another application's test
  directory now gets that helper.** `copy_suite_inputs` resolved siblings by
  reading the suite's own directory only. That is right for the common case and
  wrong whenever upstream shares a helper across applications, and it cost the
  two largest non-environmental `Unknown` blocks the OTP page carried:
  `lib/stdlib/test/io_proto_SUITE` needs `rtnode` from `lib/kernel/test` (29 of
  its 30 cases), and `lib/stdlib/test/io_ansi_SUITE` needs `shell_test_lib` from
  the same place (7 of 8). Both recorded `init_per_suite` as failed on the
  oracle as well as on DREAM, so they contributed no divergence and read on the
  page as silence rather than as a gap.

  This is the sharp edge of the tier's otherwise sound property that
  inapplicable tests cost nothing: a symmetric failure is only free when the
  symmetry is genuinely environmental. Here it was caused by setup the harness
  declined to perform, which converts real coverage into silence. `run_erl` and
  `to_erl` are both present on the pinned toolchain and on PATH, so the
  capability these suites want was available all along; only the helper was
  missing.

  A helper is now resolved across the manifest's `paths`, with the existing rule
  that other `_SUITE` modules are never dragged in. Cross-directory resolution
  is deliberately narrower than the sibling scan: only a qualified
  `module:function` reference in code counts, with comments and literals
  stripped first. A bare-token scan is safe inside one directory and is not safe
  across five, because `ts`, `dummy`, `cleanup` and `ch` are all ordinary atoms
  in suite prose and all name a helper module somewhere in the corpus, and
  `ts.erl` would in turn pull the whole `ts_*` family into every suite and change
  what `ts_install_cth` does at runtime. Measured against the pinned commit the
  qualified rule resolves four helpers across eight suites and nothing else:
  `rtnode` into `io_proto_SUITE` and `shell_SUITE`, `shell_test_lib` into
  `io_ansi_SUITE`, `erts_test_utils` into `ets_SUITE` and `erl_print_SUITE`, and
  `error_info_lib` into `code_coverage_SUITE`, `os_SUITE` and
  `trace_session_SUITE`. Only the first two of those eight had a baseline, so
  the other six gain their helper the first time anyone records them.

  A second harness defect surfaced immediately behind the first, and had to be
  fixed with it. `suite_needs_distribution` reads the suite source, and
  `io_proto_SUITE` never names a peer: every case it has reaches one through
  `rtnode:run/1`, which opens with `?CT_PEER`. With the helper present and
  distribution still off, six of the newly running cases failed
  `{not_alive, ...}` on the ORACLE and two more lost their shell to it. The
  marker scan now covers the suite plus the helpers it reaches
  for across applications, and deliberately not every sibling helper beside it:
  `kernel_test_lib` carries `test_server:start_node` and is dragged in by nearly
  every `lib/kernel/test` suite, so scanning siblings too would start a node for
  33 suites whose cases never ask for one, on the back of code they never call.

  A sweep of every committed baseline finds four suites whose `init_per_suite`
  failed on the oracle, and the other two are genuinely free:
  `erts/emulator/test/mtx_SUITE` calls `erlang:load_nif/2` on a C library that
  the corpus never builds (23 of 24 cases), and `lib/kernel/test/logger_stress_SUITE`
  skips 14 of 15 for a different reason that this change does not touch.

  What the newly running cases say, measured against the pinned toolchain:

  - `io_ansi_SUITE` now runs all 8 cases on the oracle, up from 1, and all 8 are
    divergent for one reason. DREAM's `os:cmd/1` rejects a deep character list.
    `shell_test_lib:tmux/1` calls `os:cmd(["tmux ", "-V"])`, a two element list
    of strings, and DREAM raises `badarg` with "argument 1: not a list of
    characters" where the pinned OTP runs the command. `os:command()` is
    `atom() | io_lib:chars()` and `io_lib:chars()` is a deep list, so flattening
    is the contract. The whole suite is skipped behind that one `badarg`, which
    is why 7 cases that had never run against DREAM are now recorded as
    `ADDRESS` in the baseline rather than sitting in the `Unknown` column.
  - `io_proto_SUITE` now runs 30 verdicts on the oracle, up from 1, with 29 `ok`
    and one shell expect that lost a race (`logging_gl`). It still cannot be
    recorded, for a new and better reason: DREAM aborts the run partway through
    `unicode_options_gen` with `driver wedged after the run queue drained`. The
    stall dump is the interesting part. Every process is `Waiting`, including
    `test_server_sup:timetrap/4`, and the case's own process is parked in
    `io_proto_SUITE:done/1` with `mbox=2`. A parked process holding two queued
    messages is not a drained run queue, it is a missed wake, and it is a
    different arm from the cross-scheduler signal wake that was fixed
    separately. Until that is reduced, `io_proto_SUITE` has no baseline to hold
    its findings, which is the same shape as the `io_SUITE` entry below.

- **`io_SUITE` cannot be recorded at all, so it has no baseline to hold its own
  findings.** With the io-device hang fixed the suite gets much further, but
  `cargo xtask corpus regen otp/lib/stdlib/test/io_SUITE.erl` still times out;
  the stall dump shows a process `TrapWaiting` inside `file_io_server` with the
  rest of the node idle. That is a different device from the one the io lane
  fixed and needs its own reduction. Its 127 `error_info` calls are covered by
  `dream_io_device_error_info_diff.rs` in the meantime.

  Worth stating as a gap in the tier's own design rather than only as a suite
  status. The corpus plan says a suite DREAM cannot run is not a special case: that
  is data about the suite, so it belongs in the suite's own baseline with a
  register classification. But `corpus regen` writes no file when the
  run does not complete, so precisely the suites with the most to say have
  nowhere suite-local to say it. Until that is closed, a non-recordable suite's
  findings land here.

- **RESOLVED: `binary_module_SUITE` and `ref_SUITE` are baselined.** Both were
  recorded here as aborting on `dreamvm_boot_driver:run/1 exceeded slot budget
  (1000000)`, and the hunt for a triggering case never found one because there
  was no such case. The ceiling was the bug: `DEFAULT_APPLY_SLOT_BUDGET` capped
  how much work a single `apply` directive could do, and `elixir`/`escript`
  hand a whole program to one such directive, so the budget bounded user
  programs rather than liveness. It is unbounded now, and liveness stays bounded
  by the wall-clock budgets that actually measure it.

  Re-recorded against that VM: `binary_module_SUITE` runs 21 cases on both
  engines with **7 divergent** (`badargs`, `copy`, `doctests`, `error_info`,
  `interesting`, `longest_common_trap`, `random_ref_comp`), and `ref_SUITE`
  runs 7 with **1 divergent**. Those eight are ordinary parity work, now
  visible instead of hidden behind an aborted run.

  One correction worth keeping: `ref_SUITE` is in `erts/emulator/test`, not
  `lib/stdlib/test` as recorded here — a regen by the wrong path reports "no
  suite matches" rather than finding it.

- **RESOLVED: the inverted `ref_SUITE:external_size` was the harness breaking
  its own oracle.** The case diverged the *other* way — OTP failed where DREAM
  passed — which is never a win, and it was worth more than the seven ordinary
  divergences beside it.

  Both halves are recorded as a footgun; in short, `-setcookie` reached every
  `?CT_PEER()` peer twice, once from the inherited `ERL_FLAGS` and once from
  `peer`'s own argv, and OTP's `auth:init_setcookie/3` silently discards *any*
  duplicate and falls back to `$HOME/.erlang.cookie`. C BEAM's peers therefore
  authenticated with the developer's home cookie and were rejected at the
  handshake — the oracle failing for a harness reason, across the whole
  distribution-capable tier rather than this one case. DREAM took the first
  occurrence instead, so it agreed with its peer and "passed".

  Fixed on both sides: the driver clears `ERL_FLAGS` in `main/1` after the
  emulator has consumed it, so the value reaches the origin once and no child
  twice; and `CliOverrides::from_vm_args` now resolves the cookie under OTP's
  multiplicity rule. `ref_SUITE` re-records at 7 cases on both engines, **0
  divergent**.

  The generalisation is the reason this sits in the plan rather than only in a
  commit message: a *symmetric* failure is free only when the symmetry is
  environmental, and an *asymmetric* one is a finding only when the oracle
  itself is sound. A baseline where the oracle fails is not evidence about
  DREAM in either direction, so it deserves a harder look than a divergence
  that merely runs the expected way.

- **DREAM cannot halt cleanly once `net_kernel` has started under Common Test.**
  `driver wedged after the run queue drained`, with `socket_registry` and `rpc`
  parked, after every case has already passed. Isolated by running the same
  work directory both ways: `op_SUITE` completes and exits 0 without
  distribution and wedges with it. The harness now starts distribution only for
  suites that reach for a peer, which unblocked `op_SUITE`, `small_SUITE`,
  `list_bif_SUITE` and `num_bif_SUITE` — but the underlying defect is DREAM's
  and is not fixed. A minimal `net_kernel:start` + `halt` does NOT reproduce it,
  so something Common Test leaves running is part of it.

- **Runtime compilation exceeds CT timetraps.** `op_SUITE:complex_relop` and
  `small_SUITE:test_bsr` both time out inside `compile:do_compile` — they build
  and load a module per case through `merl`, and DREAM executing the OTP
  compiler is slow enough to blow the trap. Well-attributed and consistent, and
  an adoption signal in its own right: anything doing runtime compilation, which
  includes several mocking libraries, hits the same path. Owned by the
  performance and runtime-architecture programs.

- **DREAM has no boot-time port.** OTP's `erlang:ports()` returns its
  `forker` — the `erl_child_setup` helper it spawns to fork external processes
  — and DREAM spawns them directly from Rust, so it returns `[]`.
  `guard_SUITE:type_tests`, `fun_SUITE:ordering` and `fun_SUITE:fun_to_port`
  all fail on `hd(erlang:ports())`. Classified as an intentional deviation:
  synthesising a phantom port to satisfy `hd/1` would be a false-parity mock.

- **`binary:replace/3,4` does not accept a fun replacement**, where OTP calls
  it. Recorded as a parity-register row. The in-code justification used to read
  "no DREAM consumer exercises it", which is a deferral reason the parity
  principle explicitly forbids; it now states the real one, which is that
  calling a fun needs a `BifProcess` and the `#[bif]` macro's plain form does
  not supply one.

- **Two suites are timing-marginal rather than wrong.** `queue_SUITE:oops` and
  `dict_SUITE:store` both exceeded their timetrap under host load and passed on
  a quiet host. That is the review's predicted hazard — a baseline recording a
  flaky verdict as fact — reached within an hour of the tier scaling up. It
  argues for the per-suite budget landing before the widening, which it did.

## Guardrails

- **The widened corpus does not enter preflight.** `just corpus` is correctly
  its own tier; 69 erts suites is not a preflight budget, and preflight is
  already 2,153s. At most a handful of smoke suites gate.
- **Ecosystem suites are runnable and tracked, not gating**, per the same
  reasoning — with the flakiness position above meaning "not gating" is about
  cost and cadence, not about distrusting their signal.
- **`regen-canonical` cost scales with the baseline count.** Several hundred
  baselined suites means both engines run across all of them on every pin bump,
  which is hours and requires C BEAM present. Make that path resumable and
  per-suite parallel *before* the widening, not after.

## Completion gates

Each package is proven by running it. The widening closes when `erts` suites
baseline from a cold cache with every non-pass classified. The status documents
close when they regenerate byte-identically on an unchanged pin and the
integrity tier fails on a stale one. The ecosystem manifest closes when an
anchor edit makes `check-ecosystem-anchors` fail loudly rather than pass.
