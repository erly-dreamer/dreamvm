# xtask

Layer: exempt (dev tooling, per ADR 0001)

## What this crate is

The DREAM workspace maintenance binary. `cargo xtask <subcommand>`
runs the project's build-time tooling: layer enforcement, oracle
generation and verification, fixture compilation and provenance,
BIF-registry integrity checks, the full preflight sweep, worktree
pruning, and the OTP-compatible install-tree builder. It is the home
of every check `just gate` and `just preflight` delegate to.

xtask is binary-only: it has no `[lib]` target and no library consumers. It is
therefore exempt from layer enforcement alongside the workspace's test
infrastructure, proc macros, and acceptance driver. The exact excluded set
lives beside the layer map in `main.rs`.

It links the BIF crates as direct dependencies so the registry
integrity checks (`check-bif-duplicates`, `check-shim-callers`,
`check-runtime-shims`, `check-compat-matrix`) can walk the real inventory and
`PROCESS_BIF_REGISTRY`. It consumes `cargo_metadata` to read the workspace
dependency graph for layer enforcement.

## Scope

### Subcommands

Layer + integrity gates (wired into `just gate`):

- `check-layers`: enforce the layered-architecture rule (ADR 0001).
  Reads the workspace graph via `cargo_metadata`, checks every
  runtime dependency is at a layer `<=` its dependent (no upward
  edges), and runs a Kahn topological sort to confirm same-layer
  edges form a DAG. The authoritative `layer_map` (crate -> layer)
  and the layer-excluded set live in `main.rs`.
- `check-bif-duplicates`: assert each `(module, name, arity)`
  appears exactly once across the inventory-collected `#[bif]`
  registrations and `PROCESS_BIF_REGISTRY`; assert every
  `wants_process = true` BIF (declared with either the `#[bif(...)]`
  or the namespaced `#[dreamvm_bif_macro::bif(...)]` spelling) is
  wired into `PROCESS_BIF_REGISTRY`; and flag interp-intercepted MFAs
  that are also in the BIF table without an `// #[interp_override_ok]`
  acknowledgement.
- `check-shim-callers`: report any direct `bif_*_shim` call outside
  registry field initialisers, the macro crate, and test files (the
  correct cross-BIF pattern is `bif_X_inner`).
- `check-runtime-shims`: enumerate indexed plus nonignored untracked
  production Rust sources under `crates/<crate>/src`, excluding generated and
  output subtrees, then enforce ADR 0048's byte-exact temporary runtime-shim
  marker grammar and strict `runtime-shim-ledger.toml` schema. Ledger source
  and canonical `docs/plans/**/*.md` paths must be indexed. Marker and row IDs
  must be globally unique and form an exact source-path-matched bijection.
  Review still owns the semantic judgment that each adapter is one-way and
  state-free and that its deletion gate is exact.
- `check-slice-5b-census`: parse every reachable production Rust module for
  three separate authority profiles. `default-live` follows the shipped
  default BEAM, native-process, arena, and generated-native authorities;
  `selected-beam` enables `term-heap-kernel-migration`, BEAM, and native Rust
  processes while rejecting the legacy arena and native ABI; and
  `legacy-native-execution` focuses the default generated-native owner crates.
  The generated manifests are
  `docs/design/term/slice-5b-default-live-negative-census.toml`,
  `docs/design/term/slice-5b-negative-census.toml`, and
  `docs/design/term/slice-5b-legacy-native-negative-census.toml`. Each records
  remaining owning `Term`, `OffHeapTerm`, old heap/rootset, mailbox ownership
  flag, and legacy native-product loci without merging unlike profiles.

  Locus identity is the profile, repository path, qualified AST owner, named
  member where one exists, and a deterministic AST occurrence ordinal. Source
  lines and normalized text are not identity. This keeps formatting and
  comments from rewriting the census while retaining equal-looking sibling
  fields and calls as distinct rows. Test, fault, observation, and evidence-only
  cfgs are off. Unlisted additive production features and supported-target
  predicates form a conservative source union, so an optional out-of-line
  module or Unix/Windows branch cannot hide debt merely because it is inactive
  on the developer host. `--write` deliberately regenerates all three
  manifests for review.

  Source AST traversal cannot see types emitted only after procedural or
  declarative macro expansion. The checker therefore also pins the separate
  compiler matrix probes for default, selected, and selected-plus-unsafe-JIT
  configurations. Those compiler probes remain in the heavier feature matrix;
  this integrity check verifies their wiring without compiling them again.

  The separate `slice-5b-census-exceptions.toml` ledger can remove only one
  exact current locus in one exact profile at a time. Each row repeats the
  generated normalized construct and gives a nonempty reason. Unknown fields,
  broad paths, duplicate identities, missing findings, and changed constructs
  fail before manifest comparison, so exceptions cannot silently outlive or
  widen past their structure. This cheap source check runs in `integrity-core`;
  the compilation and test matrices remain separate, heavier gates. Passing
  the census proves only that the committed debt manifests are current, not
  that the production cutover is ready.
- `check-facade-aliases`: assert `dreamvm-rustler-shim`'s hidden `__private`
  module exports every name a macro expansion reaches through it. A Rustler
  crate depends on `rustler` alone, so that module is its only route into
  DREAM: `#[nif]`, `init!`, and `#[resource_impl]` emit
  `::rustler::__private::<alias>::<Item>` directly, the `#[bif]` they lower to
  has its `::dreamvm_*::` paths rewritten onto the same aliases, and the
  shim's own `macro_rules!` bodies reach them through `$crate`. The aliases
  are hand-written per-item `pub use` lists, so a name added to a component
  crate and emitted from a macro is a two-file change whose missing half
  breaks only a ported Rustler crate, and nothing an ordinary build compiles.
  The shim's own trybuild UI suite does not cover it either: the crate
  trybuild generates carries the component crates as direct dependencies, so
  the macro's facade rewrite short-circuits and those fixtures never reach
  `__private`.
  The invariant is one-directional (everything emitted must be exported, not
  the reverse), the crate-to-alias map is read from the macro's own
  `facade_alias` rather than duplicated, and the `#[bif]` arms no `#[nif]`
  lowering can select carry a documented exclusion naming the pin that makes
  them unreachable; the check fails when a pin moves. `dreamvm-native`'s
  `__private` re-exports whole crates and so is structurally immune, which is
  why only the shim is checked.
- `check-compat-matrix`: cross-check `docs/reference/beam-compat-matrix.md`
  against the BIF inventory: missing rows, stale rows, status
  mismatches.
- `check-doc-style`: enforce the double-hyphen rule on the
  documentation ladder (`docs/` plus the top-level `*.md` files).
  CLI flag names, fenced and indented code blocks, inline code spans
  that may wrap across a line break, table separator rows, `--` used
  as a table no-data marker, HTML comments, and link targets are
  exempt. Files still carrying violations are listed with a reason in
  `crates/xtask/doc-style-baseline.txt`, a ledger that only shrinks:
  a listed file that has been cleaned fails until its line is deleted.
- `check-fixture-provenance`: for every committed `.beam`, assert a
  provenance entry exists and the `.erl`/`.S` source SHA-256 matches
  the recorded hash; flag orphan provenance records.
- `check-trace-oracle`: OTP-free provenance check for the observability
  trace oracle (`crates/dreamvm-sched/tests/oracles/trace_oracle.toml`):
  the committed `[provenance].otp_version` matches the `mise.toml` pin,
  every `[[scenarios]]` block names an existing fixture `.beam`, and no
  `events` block is empty. Mirrors `check-fixture-provenance`.
- `surface-inventory`: render and verify
  `docs/reference/rust-sdk/surface-inventory.md` and fail if a first-party
  public verb or SDK module is untiered or the page drifted. Loader-only
  `PrivateNif` helpers are parsed but omitted from this public surface.
  `--write` regenerates the page. Wired into `just gate`.
- `check-process-exit-callers`: reject scheduler process-removal call
  sites that bypass owner revocation. Its roots are the layers that hold a
  `ProcessKernel` or run against a standalone table one owns: `dreamvm-sched`,
  `dreamvm-interp`, `dreamvm-host-runtime`. A crate holding only a
  `&mut ProcessTable` is out of scope by construction rather than by oversight,
  because it has no registry to revoke against; the subcommand's own rustdoc
  carries the reasoning, the measured effect of widening to `dreamvm-node`, and
  the receiver-anchoring limit. Wired into `just gate`.

- `check-test-deadlines`: reject a test whose own wall-clock budget sums to at
  least the `cargo nextest` cap that applies to it. The cap `SIGKILL`s and
  reports "test timed out"; the test's own deadline panics with the child
  process's output, so an inverted ordering makes the useful diagnostic
  unreachable exactly when a run wedges. Scans `crates/*/tests/`, exempts
  `#[ignore]`d tests (the acceptance recipes run those through `cargo test --
  --ignored`, under no cap), and reads the caps out of `.config/nextest.toml`.
  A budget counts four ways: bare `Duration` literals, a named budget once per
  USE (a 60-second constant spent on three sequential waits is 180 seconds of
  deadline, not 60), `scaled(..)` at the debug value every ordinary sweep runs
  it at, and the DURATION operand of a coreutils `timeout(1)` spawn. A name
  resolves only when its declaration binds nothing but a duration, so a `let`
  holding the RESULT of a bounded call is not mistaken for a budget.

  The `timeout` operand is charged once per call to the function or closure that
  spawns it, which is the one place this check resolves calls rather than
  reading a body. It has to: of the seventeen `timeout` spawns in the workspace,
  one sits in a test body and the rest are a helper or a closure down, so a
  body-local scan reads eleven files as stating no budget at all. A bound
  FORWARDED as a `Duration` the caller states is not charged again, because the
  `Duration` axis has already billed that caller.

  A budget computed at run time, or a `Duration` living entirely in a helper, is
  still invisible, so the sum is a floor on the inversions present rather than a
  bound. How TIGHT a bound is falls outside the check entirely: sizing one to
  its work is measurement, and an ordering check has none. Wired into
  `just gate`.

- `check-build-locks`: reject a committed `dream.build.lock` whose resolution no
  longer matches the workspace's. The committed build locks are generated
  artifacts that `dreamvm build --locked` seeds an assembly with, so one moved
  dependency edge anywhere in the runtime invalidates every one of them at once.
  For each lock it writes a throwaway crate mirroring the `[dependencies]` and
  `[patch.crates-io]` that `dreamvm-cli`'s `generate_cargo_toml` emits, seeds it
  with the committed lock, and runs `cargo metadata --locked --offline`: the
  assembly's own verification, minus the compile. Enumerates from `git ls-files`
  rather than walking `examples/`, because the three locks under `acceptance/`
  go stale on the same edges and only `just acceptance` assembles them. Compares
  the whole graph, not just the package set: `--locked` rejects a moved
  dependency edge between two unchanged versions, and such an edge is invisible
  to a package-set comparison. The probe manifest and `build_cmd.rs` describe
  the same generated crate and must change together; drift cannot report a
  stale lock as fresh, because `--locked` rejects surplus and missing entries
  alike, so it surfaces as a stale report that regenerating does not clear.
  Wired into `just gate`.

External example gates (wired into preflight and exposed as `just` recipes):

- `check-sdk-consumer`: compile and test the public Rust facade from
  standalone consumer workspaces. It covers the default, native-only, and
  feature-unified application shapes, a test helper that depends only on
  `dreamvm-test`, and the Rust-first examples.
- `check-supervised-counter`, `check-erlang-interop`,
  `check-native-extension`, and `check-gleam-interop`: assemble the checked
  mixed-language examples with the pinned producer tools. The Erlang, native
  extension, and Gleam checks copy only the resulting executable to a clean
  directory and exercise the BEAM-to-Rust boundary with no language tool or
  source tree available. The Erlang check also runs its pinned rebar3 archive
  through the assembled executable twice, changing source and `priv` data
  between runs while the host `PATH` is empty. The Gleam check runs two
  equivalent source and `priv` revisions with only the assembled executable's
  BEAM tool entries on `PATH`.
- `check-ported-nif`: compare a Rustler NIF with its DREAM-native port under
  stock BEAM.

Oracle generation + verification (ADR 0008):

- The `gen-*-oracle` family: per-crate oracle commands, in two tiers
  (ADR 0008 amendment: "Generator must regenerate; a narrow `curated`
  carve-out is the only exception"):
  - **Full regenerators** drive the pinned toolchain over the *entire*
    committed input set and rewrite the oracle from the toolchain's
    actual output (the generator, not a human, authors each value); a
    `curated = true` + `curated_reason` carve-out covers genuinely
    non-reproducible entries. Each pairs a writing `gen-*` path with a
    read-only `verify_*` path the aggregate sweep uses. The set:
    `gen-asn1-oracle`, `gen-exception-oracle`, `gen-bif-oracle`,
    `gen-interp-oracle`, `gen-loader-oracle`, `gen-crypto-oracle`,
    `gen-lists-oracle`.
  - **Spot-checkers** drive `erl -noshell` (or `iex`) over a
    representative subset and confirm the committed oracle still matches
    the canonical implementation, without rewriting the file. The set:
    `gen-counters-oracle`, `gen-process-oracle`,
    `gen-gc-oracle`, `gen-maps-oracle`, `gen-persistent-term-oracle`,
    `gen-code-server-oracle`, `gen-ets-oracle`, `gen-pg-oracle`,
    `gen-application-oracle`, `gen-logger-oracle`,
    `gen-distribution-oracle`, `gen-zlib-oracle`, `gen-zstd-oracle`
    (the `zstd:*` NIF oracle: frames, parameters, dict ids), and
    `gen-jiffy-oracle` (conditionally live; builds jiffy from source, skips
    gracefully when the build env is absent; reads its input set from the
    committed TOML).
  - `gen-messaging-oracle` captures the actual OTP mailbox messages used by
    the `dreamvm-messaging` differential as one ETF transcript. Its `--verify`
    mode compares a stable protocol projection because runtime pids, refs,
    node names, and connection ids are intentionally opaque.
  - Receive queues and selective receive are owned by `dreamvm-process`; their
    maintained mailbox differential is therefore part of
    `gen-process-oracle`. There is no separate mailbox-value-crate oracle.
  - `gen-maps-oracle` is the next conversion target but is blocked: its
    inputs are not in the TOML (`args = []`); the consuming test builds
    each map keyed by an `oracle_tag`, so a TOML-only regenerator cannot
    reconstruct the call. Closing it needs the same interp-driven harness
    the lists `ho_only` entries also wait on.
- `gen-trace-oracle`: the systematized ADR-0008 trace differential
  (observability). Runs a curated, extensible scenario set (call /
  return_trace / message / procs / the three timestamp variants /
  dbg-smoke) under the pinned OTP via an embedded escript, captures the
  exact tracer-message sequence, normalizes it (pids/refs ->
  `$pid`/`$ref`; the `{trace_ts,...}` timestamp element -> `$ts_now` /
  `$ts_mono` / `$ts_strict` shape placeholders), and verifies the committed
  `trace_oracle.toml` against the live OTP. `--write` regenerates the
  oracle from the capture (audited; drops per-scenario comments, re-add by
  hand). The DREAM half of the differential (replaying the same scenarios
  and asserting against the same committed oracle) is
  `crates/dreamvm-sched/tests/trace_oracle.rs`.
- `gen-asn1-oracle`: a full regenerator that drives OTP's `asn1rt_nif`
  NIF and rewrites `asn1_ber_oracle.toml` in place. A separate
  verify-only path (regenerate-in-memory + compare, never write) is what
  the aggregate sweep uses so it stays read-only. The other full
  regenerators (exception / bif / interp / crypto / lists) follow the
  same writing-`gen` + read-only-`verify` shape.
- `gen-all-oracles`: run every oracle command and aggregate
  pass/fail into one report. Verification-only: it never mutates a
  committed oracle (the asn1 entry runs in verify mode), so it leaves
  the worktree clean. Useful for pre-tag verification and CI.

Fixture management:

- `gen-fixtures`: recompile `.beam` fixtures from `.erl` sources
  under each fixture location's `sources/` via the mise-pinned
  `erlc`, and rewrite `.provenance.toml`. Provenance covers `.erl`
  and `.S` (hand-crafted assembly) sources that have a committed
  `.beam`. Source, OTP-version, or compile-pipeline changes trigger a
  rebuild; `--force` rebuilds unconditionally.
- `verify-fixtures`: a read-only check that confirms each recorded
  `.erl`/`.S` hash still matches its source (no OTP toolchain needed).
- `verify-fixtures-deep [STEM ...]`: read-only, recompiles all Erlang
  fixtures, or only the named stems, through the pinned pipeline and
  byte-compares them with the committed files. A full run is deliberately
  opt-in because it starts hundreds of compiler processes.
- `verify-otp-fixtures`: byte-compare each committed `otp/<mod>.beam`
  against the pinned OTP install's copy (OTP-pin drift check).
- `refresh-fixture-provenance`: record new precompiled fixtures and
  recipe-generated assembly/escript fixtures without OTP. It refuses to
  update a changed, previously recorded `.erl` source because a hash-only
  refresh cannot prove that its `.beam` was rebuilt.
- `normalize-fixture-paths`: rewrite committed Elixir `.beam` fixtures so
  the `Dbgi`, `Docs`, `CInf`, and `Attr` chunks carry the in-tree relative
  source path instead of the absolute host/slot path `elixirc` bakes in.
  `module_md5` is preserved (none of those chunks are in
  `beam_lib:md5_chunks/0`). Elixir fixtures must be run through this after
  `elixirc`; idempotent.

Reporting + lifecycle:

- `boot-aot-inventory`: consume one exact JSON-lines code-loader transcript,
  one canonical reference artifact manifest, and repeated ordered runtime and
  application ZIP inputs. Runtime archive labels and SHA-256 identities must
  exactly match the `RuntimeIdentity` in the reference manifest. The command
  requires one initial `resolved` / `prepared` / `published` event per module
  and identical populations at all three boundaries. It then resolves each
  published name to exactly one `<app>/ebin/<module>.beam` entry across all
  supplied archives. Missing, duplicate, byte-size-drifted, or differently
  named BEAM inputs fail closed. The exact bytes are parsed and lowered with
  the linked complete BIF table, then passed to
  `project_static_module_aot`. The canonical JSON packet retains transcript,
  reference-manifest, ordered archive, and runtime provenance; complete
  `LoadedModuleInfo` including `on_load`; raw BEAM identity; every admitted or
  typed-rejected source entry; generated roles, final sizes, materials,
  contexts, and relocations; canonical IR external-call sites; and per-module
  and total coverage and fallback ceilings. `content_sha256` hashes the compact
  canonical packet with that field set to JSON `null`. This is an offline
  maintainer diagnostic. It does not load, register, or publish native code,
  and it states that runtime hook, catalog, and dispatch attribution is absent.
- `native-text-corpus`: reuse the exact boot transcript, reference manifest,
  archive resolver, runtime identity, and linked ABI checks from
  `boot-aot-inventory`, then merge that observed load order with repeated
  named `--beam-root NAME=PATH` and `--beam-list NAME=PATH` populations.
  Roots are recursively enumerated; lists resolve relative to the list file.
  Both forms reject symlinks, traversal, non-normal paths, duplicate logical
  sources, and oversized inputs. A list file, every component of its own path,
  and every component of each listed target must be non-symlinks; canonical
  targets must remain inside the list directory. Population, archive, root,
  and list labels use one printable path-free ASCII grammar. Normalized
  relative-path inventories are sorted and hashed, and no host path enters the
  packet. Each parseable module is lowered and keyed once, then the
  non-default tool-only JIT seam traverses the real prepared build, object
  emission, P1 load, P2 seal, and final drop. The versioned compact JSON binds
  a fingerprinted current provider and ABI tuple, measurement build identity,
  typed host support, and target page size to typed parse, lowering, key,
  no-definition, diagnostic-rejection, and completion terminals. The path-free
  build basis contains source revision and dirty state, rustc identity, Cargo
  profile, target, and every relevant JIT feature bit. If that basis is not
  exact, measurement evidence is typed unavailable. The packet records exact
  declarations, object reservation, actual map and metadata extents,
  protection and seal dispositions, slack, lifecycle accounting, unavailable
  costs, and failures. A P1 rejection carries the exact extents of every map
  actually created and its applied relocation count. A P2 rejection carries
  the unpublished draft's exact map extents and complete planned relocation
  inventory. A late observation-join rejection retains the completed safe
  actuals and lifecycle boundaries; an early join carries no loader evidence.
  Every row is shape-checked and its applicable load, object, scratch,
  final-owner, map, mapped-byte, relocation, and terminal-retirement equations
  run before hashing.
  Load-order and unique-artifact aggregates carry checked sums, maxima,
  nearest-rank percentiles, checked lifecycle totals and conservation, exact
  duplicate parseable module-generation groups, and a per-candidate
  conservative coexistence ledger. The
  ledger adds prior retained bytes, current retained owners and mappings, and
  the current transient peak. A required candidate without exact actuals, or
  saturated accounting, or unavailable build, host, or page evidence makes the
  high-water result typed unavailable rather than zero or partial. Differently
  hashed generations of one module, repeated
  source provenance, provenance drift, and different pointer-free observations
  for one exact duplicate artifact fail closed. The packet has canonical input
  and content hashes and grants no object, map, address, owner, store, binding,
  publication, or invocation capability.
- `capture-native-code`: load one exact raw `.beam`, take only the
  `RuntimeIdentity` from a strict reference artifact manifest, and construct a
  fresh static key with the current compiler and target policy. The first
  command accepts only an exact Entry label. It compiles that function through
  both the static object and finalized live JIT producers. When both tiers
  admit the definition, it requires their source identity, definition, MFA
  navigation, backend family, comparison key, recipe, source table, semantic
  decisions, canonical completed CLIF, and Cranelift version to match. When
  static admission rejects an external BIF call but live JIT admits its caller,
  it instead requires one exact static rejection and one live definition for
  the same raw source, Entry, MFA, backend, comparison key, and helper ABI. The
  certificate names the external call's BEAM offset and MFA, live dispatch-slot
  lowering, interpreter trampoline fallback, and static-table BIF dispatch.
  It separately projects helper catalog identities
  and their source sites, and requires the static, live, and comparison-key
  helper ABI fingerprints to agree. Its stdout certificate reports the shared
  CLIF hash for matched definitions or the live CLIF hash for a boundary route,
  source and decision counts, and each helper ordinal with its BEAM or synthetic
  attribution before persisting both strict records through
  `NativeDiagnosticDirectory`. The reference helper and BIF ABI fingerprints
  must match the inventories linked into xtask before compilation. The output
  path must be absent or empty before compilation. Producer policy, placement,
  and final bytes remain deliberately tier-specific. Each record publication
  is atomic, but the two publications are not one filesystem transaction. An
  I/O failure may leave the first complete record, so retry into another empty
  directory after resolving the failure.
- `inspect-native-code`: decode exactly one strict native diagnostic record
  and select one definition by exact entry label, role, and artifact or
  comparison digest when the record carries one. It renders producer and
  comparison dimensions, MFA navigation, recipe and semantic decisions,
  BEAM-offset and synthetic source attribution, compiler text and hashes,
  machine bytes, frame data, relocations, and deterministic x86_64 GNU/Linux
  disassembly. `--objdump <PATH>` selects a GNU-compatible disassembler;
  the default is `objdump`. Live addresses are visibly process-local and
  excluded from comparison. This is an opt-in maintainer report, not a gate.
- `bif-gap-sweep`: enumerate BIF MFAs called by OTP modules on disk
  that DREAM does not yet implement and are not autoloadable, grouped
  by called module and sorted by distinct-caller count. Its known-BIF filter
  includes only public global registrations, so loader-only helpers cannot
  hide a public compatibility gap. A developer-facing report (plain stdout),
  not a gate.
The conformance corpus tier. These run upstream projects' own test suites,
unmodified, on both engines, and compare them per case:

- `upstream-corpus <refresh|path NAME>`: fetch a pinned upstream corpus by
  commit, or print where one is cached. Tags derive from `[canonical]` in
  `otp-matrix.toml`, so a toolchain bump is one edit and a stale corpus tag is
  a check failure rather than a silent mismatch.
- `corpus <run|regen> SUITE`: run one upstream suite under both engines and
  compare it against its committed baseline, or re-record that baseline. `run`
  re-runs DREAM alone and compares per-case verdicts and, for the cases that
  did not pass, the recorded reason. It refuses to compare against a partial
  record.
- `corpus-run-all` / `corpus-regen-all`: the same, across the whole corpus,
  `--jobs` at a time. `corpus-regen-all --rerecord` re-records suites that
  already have a baseline, which is what a toolchain bump needs.
- `corpus reap [--check] [--all-slots | DIR...]`: kill, or with `--check` only
  report, corpus processes still running under a `corpus-run` directory. A run
  the harness no longer owns is a leftover by construction, and the emulators
  it started keep a core apiece. The runs sweep for their own leftovers
  automatically, so this is for looking at a host directly. With no directory
  named it sweeps this worktree's; `--all-slots` sweeps every `corpus-run`
  directory a live process names, wherever it is, because the leftovers are
  charged to the whole host and a worktree cannot read a sibling's target
  directory to name it. Explicit directories cover the case where someone has
  read a process table and knows which root to clear. The sweep cannot tell a
  leftover from a run somebody is deliberately doing right now, which across
  slots means `--all-slots` will kill a sibling's live run: look with `--check`
  first whenever another slot might be working.
- `corpus-status [CORPUS|--check]`: regenerate the per-corpus status pages
  under `docs/reference/conformance/` from the baselines. `--check` is in the
  integrity tier, so a stale page is a gate failure.
- `corpus-coverage [--check]`: every suite in the corpus has a committed
  baseline.
- `check-corpus-classification`: no recorded divergence is still
  `UNCLASSIFIED`. Deliberately outside both `gate` and `preflight`: it is
  expected-red until the recorded backlog is classified.

A recorded run has to prove it FINISHED, because a truncated one is otherwise
indistinguishable from a small clean suite: it holds a genuine prefix of the
cases, all agreeing, with nothing saying the rest never ran. Two independent
gates decide it, and either one failing records the run as a `truncated`
abort. The first is the driver's own classification of what `ct:run_test/1`
returned, decided in Erlang where the shape can be matched exactly. The second,
and the stronger, is the position of Common Test's `=elapsed_time` trailer at
the end of `suite.log`. Position rather than presence: Common Test prints that
trailer for the tester while it is unwinding from a crash, so a file that
merely CONTAINS one may still be a log that died on its feet. Both
are Common Test gates and so cover the OTP corpus only; ExUnit writes no
equivalent trailer and the Elixir and Phoenix corpora are not covered by them.

Agreement is per case AND per reason. Two engines that both fail a case, for
two unrelated reasons, agree about nothing, and pure verdict equality recorded
exactly that as DREAM matching C BEAM for every symmetric failure and every
symmetric skip in the corpus. A case both engines reached the same not-`ok`
verdict on is therefore divergent unless their reasons match too, and the
divergence row carries both engines' own words so the row can be classified.

Reasons come from Common Test's `=result` line, joined across the continuation
lines a pretty-printed term wraps onto, because the continuation is where the
answer usually is. The VERDICT still comes from the first line alone, so a failure
term carrying the word `skip` cannot turn a failure into a skip. The comparison
runs over a normalised form: layout whitespace, pids, refs, ports, funs,
filesystem paths and node names are replaced by their class, because the
harness gives the two engines different identities, different work directories
and different node names by construction, and a longer identity moves every
line break after it. Everything else is the engine speaking and is kept,
integers especially, since an errno, an expected value or a frame's line number
is usually the whole answer. The recorded excerpt is bounded; the comparison is
over the whole text, so nothing is decided by the cut.

This is a Common Test capability, like the completeness gates: ExUnit's trace
line carries no machine-readable reason, so the Elixir and Phoenix corpora
record verdicts alone. An absent reason is never a difference; treating it as
one would file every Elixir symmetric failure as divergent on the strength of a
harness limitation.

`corpus run` compares reasons too, and needs its own recorded copy to do it. It
re-runs DREAM alone, and the divergence rows exist only where the two engines
differ, so those rows cannot tell it whether an unchanged verdict still has an
unchanged reason behind it. `[suite.dream_reason]` carries one normalised
reason per case DREAM did not pass, and a re-run that reaches the same verdict
by a different route is reported under `same verdict, different reason` rather
than as a match. Cases that passed are not recorded: `ok` is the whole answer,
and four fifths of the corpus passes.

That table is recorded WHOLE where a divergence row's excerpt is bounded,
because the two are read by different readers. An excerpt is for a person
classifying a row, and 400 characters is where the error term and the raising
frame end; this text is a comparison key, so a cut would silently decide the
comparison. Over the corpus as recorded, most excerpts already run past that
cut, so a truncated key would be blind on the majority of exactly the rows it
exists to watch.

A baseline that records no reason for a case is not compared on one. That is
what keeps every ExUnit and package baseline verifiable, and it is also the
migration path: a baseline recorded before this table existed keeps verifying
on verdicts alone until it is re-recorded.

A case name is not unique within a Common Test suite. A group is expanded
wherever `all/0` names it, so a case listed in two groups runs twice, and a
baseline records the second and later runs under `<case> #2`, `<case> #3`.
Numbering is by occurrence, which compares across the two engines because both
run the same `.beam` and Common Test writes a result even for a case it
auto-skips. Common Test's own `init_per_*` and `end_per_*` fixtures are
excluded and stay collapsed under one key: they repeat once per group by
construction, and numbering them would add a row per group to every grouped
baseline without measuring anything more.

- `prune-worktrees`: remove stale `.claude/worktrees/agent-*`
  worktrees and their `/tmp/dream-wt-*` build caches. Strategies:
  `merged` (default; zero unmerged commits), `ttl` (`--ttl-days N`),
  `both`. The worktree the command runs from is ALWAYS skipped,
  unconditionally; `--keep-current` is an accepted no-op retained for
  recipe compatibility. `--dry-run` previews without acting.
- `install`: produce the OTP-compatible DREAM install tree under
  `~/.local/share/dream/<vsn>/` (`bin/dreamvm`, DREAM compatibility links,
  an external-EPMD shim, erts links, and OTP_VERSION). Requires
  a prior `cargo build --release -p dreamvm-cli`.
- `preflight`: the full local CI sweep that `just preflight`
  delegates to. Before starting the workspace sweep, it prepares missing Hex
  and rebar3 archives, the Hex registry cache, and packages named by committed
  CLI fixture locks, then verifies the pinned Erlang, Elixir, Gleam, and
  cargo-nextest installations, the prepared caches, and Unix PTY support. It
  then runs
  `fmt --check`, `build`, `clippy -D warnings`, the nextest and doctest suites,
  the default/native-only/feature-unified external Rust consumers, the strict
  launcher differential, the JIT `unsafe-jit` stages, and the full `just gate`
  integrity set. Its "all required gates green" claim covers every gate `just
  gate` treats as mandatory; missing release prerequisites are errors, not
  skips.
- `check-preflight-prerequisites`: run only the strict, read-only environment
  check used after `preflight` prepares dependencies. Useful after setting up
  or changing a machine.

## Out of scope

### Out of domain

- **Runtime VM behaviour.** xtask is build-time tooling; it has no
  BEAM-observable runtime surface. It does not interpret bytecode,
  schedule processes, or speak distribution. The oracles it generates
  pin the *consuming* crates' behaviour; xtask itself has nothing for
  an oracle to assert against.
- **Diagnostic evidence construction or storage policy.** The compiler
  adapters own record evidence and `dreamvm-native-code` owns canonical
  storage and naming. xtask owns only the explicit maintainer orchestration
  that selects one Entry definition, verifies the matched pair, and invokes
  those existing boundaries. It does not define another codec, filename,
  compiler observer, or general dump registry.
- **Compiler reimplementation.** Fixture compilation is delegated
  entirely to `erlc` (and future `elixirc`/`gleam`) via `mise exec`.
  The `gen-fixtures` path is a thin shell driver.
- **Oracle file authorship.** xtask drives the canonical
  implementation and writes/verifies oracle files; the oracle's
  *home* is the consuming crate's `tests/oracles/` directory, not
  this crate.

### Deferred (with engineering reason)

- **Reason recording for the ExUnit and package corpora.** `corpus run`
  compares recorded reasons for the Common Test corpus. The Elixir and Phoenix
  corpora cannot join it: ExUnit's trace line reports a verdict and no
  machine-readable reason, so those baselines record verdicts alone and their
  symmetric failures stay outside both the divergence comparison and `run`'s
  reason comparison. Closing it needs a reason out of ExUnit itself (a
  formatter that emits one per case) rather than anything this crate can parse
  out of the existing output. The affected population is small and
  measured: on the corpus as recorded it is roughly a hundred cases across
  twelve files, against the Common Test corpus's two thousand-odd.

- **`.gleam` / `.ex` fixture compilation.** The `gen-fixtures` switch has
  reserved arms for both. Current language coverage builds complete Mix and
  Gleam application graphs through the assembly producers instead. A
  standalone fixture path should land when a compatibility test needs a
  committed language-generated `.beam` and can define its compiler inputs and
  provenance precisely.

## Definition of done

- `check-layers` is wired into `just gate` and `just preflight` and
  enforces both the upward-edge rule and same-layer DAG acyclicity;
  every workspace crate is in `layer_map` or the excluded set
  (verified by a unit test).
- The integrity gates (`check-bif-duplicates`, `check-shim-callers`,
  `check-runtime-shims`, `check-facade-aliases`, `check-compat-matrix`,
  `check-doc-style`, `check-fixture-provenance`) are wired into `just gate`
  AND `just preflight`, so a green preflight implies a green gate set.
- `preflight` prepares lock-derived Mix dependencies, fails before the build
  when a required pinned tool or Unix PTY facility is unavailable, and runs
  the ignored pinned-launcher differential on Unix.
- The oracle commands drive the pinned OTP toolchain; `gen-all-oracles`
  is verification-only and leaves the worktree clean.
- `gen-fixtures` records `.erl` and `.S` provenance and refreshes it on a
  source, OTP-version, or compile-pipeline change. `verify-fixtures-deep`
  byte-compares canonical recompilation when a release or fixture change needs
  the stronger check.
- A corpus baseline never counts a symmetric failure as agreement. Two engines
  that reached the same not-`ok` verdict are compared on their reasons too, and
  the divergence row records both. `corpus run` compares reasons as well as
  verdicts, against a `[suite.dream_reason]` table holding one whole normalised
  reason per case DREAM did not pass, so a case that keeps failing for a new
  reason fails the run instead of reading as a match. A case with no recorded
  reason is compared on its verdict alone, which is what keeps the reasonless
  corpora and the not-yet-re-recorded baselines verifiable. Focused unit tests over real captured
  `=result` text pin the multi-line read, the failure reason that says `skip`,
  the symmetric failure for two different reasons, the same failure under two
  runs the harness varied, the runner that reports no reason at all, and what
  normalisation must not erase.
- A corpus baseline never claims a run finished without evidence. A Common
  Test run is recorded as complete only when the driver reports a finished
  tally AND `suite.log` ends on the `=elapsed_time` trailer; anything else is
  a `truncated` abort, and the partial-record path takes it out of agreement
  and divergence counting. Focused unit tests over real captured logs pin the
  finished case, the stops-mid-case case, the trailer-then-crash case that
  makes position rather than presence the test, and the empty log.
- A case a suite runs more than once is recorded more than once. A repeated
  name takes `#2`, `#3` and so on by occurrence, Common Test's own fixtures
  stay collapsed, and a case that runs once keeps its bare name unchanged. A
  focused test over a real captured log pins all three, including that the
  earlier PASS survives a later group's skip.
- `prune-worktrees` never deletes the worktree it runs from.
- `capture-native-code` refuses a populated output directory, non-Entry roots,
  missing or multiply observed records, and any mismatch in either the shared
  definition contract or the exact static-rejection/live-definition route
  before it persists either side of the pair.
- `boot-aot-inventory` refuses a transcript whose successful load boundaries
  differ or repeat, runtime archives that drift from the reference identity,
  and every missing, ambiguous, or name-drifted published BEAM entry. Its
  compact JSON is deterministic and self-hashed.
- `native-text-corpus` refuses ambiguous module generations and source
  provenance before emitting a packet. Focused real-fixture and filesystem
  tests pin canonical root/list ordering, normalized-list hashes, rejection of
  list and target symlink components, label grammar, provider fingerprinting,
  typed failure and no-definition terminals, terminal-shape and lifecycle
  conservation, exact duplicate parseable module-generation reporting,
  checked aggregation, self-hashing, and a committed x86_64 Linux budget
  golden plus an unsupported-host packet shape.
- The load-bearing pure logic (layer-map coverage, upward-violation
  detection, `bif-gap-sweep` caller-union and known-BIF aggregation,
  the wants_process dual-spelling scan, fixture provenance triggers,
  worktree-protection predicate) carries focused unit tests.

## Test strategy

- **Crate-internal unit tests.** xtask's pure logic is tested with
  constructed inputs: the layer-map coverage check and upward-edge
  detection (planted graphs), the same-layer DAG check (live
  `cargo metadata`), the BIF-attribute parsers (synthetic source
  snippets covering both `#[bif(...)]` and
  `#[dreamvm_bif_macro::bif(...)]` spellings), the provenance
  drift-trigger and hash helpers, the worktree-porcelain parser, the
  argument parsers, capture output precondition, current-worktree protection
  predicate, and runtime-shim marker, schema, uniqueness, source-boundary,
  path, and bijection rules. A committed source-and-ledger fixture exercises
  the complete runtime-shim validator through filesystem reads.
- **Real native capture.** The committed `jit_bitmatch:sum32/2` fixture is
  loaded and lowered with the complete built-in BIF table. Its static and live
  `.ndg` records are decoded, checked across every required matched dimension,
  and passed through the inspector renderer without starting an external
  disassembler. The proof requires one `BsMatch` helper at a real BEAM source
  site and corrupts that helper identity to prove the comparison fails closed.
  The committed `subsys_counters:add_loop/2` fixture separately proves that its
  `counters:add/3` CallExt site produces an exact static admission rejection,
  a finalized live body containing dispatch-slot `call_indirect`, and a typed
  deopt exit for interpreter-trampoline replay.
- **Real offline boot closure.** Temporary runtime and application ZIPs carry
  committed `rec_mutual.beam` and `on_load_ok.beam` fixtures. A synthetic
  transcript uses the real code-loader JSON event shapes, and a real emitted
  manifest supplies the runtime identity. Tests require repeated packet
  equality, verify the self-hash, retain the `on_load` callback and external
  IR edges, and fail closed for duplicate publication, a missing module,
  ambiguous archive entries, runtime archive drift, and BEAM module-name
  drift.
- **No differential oracle for xtask itself.** Per ADR 0008's
  "Optional" category, xtask has no independently-BEAM-observable
  behaviour; the oracle discipline applies to the crates it generates
  oracles for, not to the generator.
- **Live-tool paths are exercised through use.** The OTP-driving
  paths (oracle generation, fixture compilation) are validated by
  running the real `gen-*` / `gen-fixtures` commands against the
  pinned toolchain; they are not mocked.

## Runtime stance

Sans-io build-time tool. xtask spawns subprocesses (`cargo`, `git`,
`mise exec -- erlc`/`erl`, `du`) via `std::process::Command` and does
blocking filesystem I/O, but it has no async runtime: no `tokio`, no
`async-std`. It runs to completion and exits. Per ADR 0002 the sans-io
discipline is about the runtime tier; xtask has no runtime tier and is
never part of any shipped crate's compiled output.

### Child process lifetime

Every subprocess xtask starts is killable as a GROUP and dies with the run.
The corpus harness starts BEAM emulators, and an emulator that outlives its
harness spins a core until someone notices: an interrupted regen once left an
escript at 96% CPU for 53 minutes and distribution emulators up to 4.7 hours
old, which every measurement taken on that host in the meantime charged to real
work.

Four mechanisms, because no one of them covers every escape:

- Bounded children are spawned into their own process group and killed as a
  group, so an escript's emulators go with it. `Child::kill` signals one pid,
  which is the wrong granularity for anything that starts a VM.
- `SIGINT` / `SIGTERM` / `SIGHUP` reap the child tree before exiting.
- A watchdog notices the parent going away and stops. `cargo run`
  exec-replaces itself with the binary, so a signal sent to a backgrounded
  `cargo xtask ...` does reach this process; a `just` recipe is `just` -> a
  generated `bash` -> `cargo xtask`, and killing the pid the launcher printed
  leaves the xtask below it running with a new parent.
- `corpus reap` finds leftovers by the work directory they are running in,
  which is the only handle left on a process that called `setsid` (`run_erl`,
  `erl -detached`) and was reparented away. Two signatures: a path named in the
  argv, and `/proc/<pid>/cwd`. The second is there because a suite's peer
  emulators name no path at all (`erl -noinput -sname a1@b -eval
  net_adm:ping(...)`, `erl -noshell -heart -sname heart_SUITE-reboot-50-...`)
  while still sitting in the run's directory. A cwd is weaker evidence than a
  named path, so it counts only for the emulator and the programs it spawns;
  otherwise a sweep would kill a shell somebody had `cd`'d in to read logs. It
  also reaps the private `epmd` those leftovers name, since a stale one keeps
  answering for the node names of a run that no longer exists. The corpus
  commands sweep before they start. The sweep takes several roots at once and
  can discover them, since a slot cannot read a sibling's target directory but
  every run publishes its work directory. It excludes this process's ANCESTORS
  as well as its descendants: a sweep is normally launched from a shell whose
  command line names the very directory being swept, so without that the sweep
  kills its own launcher. The reported age comes from `starttime` in
  `/proc/<pid>/stat` against `/proc/uptime`, not from the mtime of
  `/proc/<pid>`, which is not process creation time and read the same for every
  leftover regardless of when it started.

`SIGKILL` of xtask itself is not covered: nothing a process installs survives
it, and closing that would need `PR_SET_PDEATHSIG` through an `unsafe`
`pre_exec` hook. The work-directory sweep is the recovery path for it.

## Dependencies

- `cargo_metadata`: read the workspace dependency graph for
  `check-layers`.
- `dreamvm-bif-erlang` and the per-crate BIF registries
  (`dreamvm-bif-lists`, `-maps`, `-crypto`, `-asn1`, `-inet`, `-ssl`,
  `-file`, `dreamvm-persistent-term`): linked so the registry
  integrity checks and `bif-gap-sweep` walk the real BIF surface.
- `dreamvm`, `dreamvm-atom-table`, `dreamvm-ir`, `dreamvm-interp`,
  `dreamvm-jit-cranelift`, and `dreamvm-native-code`: assemble the complete BIF
  inventory, strictly lower one raw module, invoke the two existing diagnostic
  producers, validate their match contract, and persist their canonical
  records.
- `erly-beam-format`: parse OTP `.beam` ImpT/ExpT chunks in
  `bif-gap-sweep`; parse, chunk-rewrite, and re-emit `.beam` fixtures in
  `normalize-fixture-paths`.
- `erly-etf`: decode and re-encode the `Dbgi`/`Docs`/`CInf`/`Attr` ETF
  payloads (handling the compressed `Dbgi`/`Docs` wrapper) in
  `normalize-fixture-paths`.
- `flate2`: re-compress `Dbgi`/`Docs` chunk payloads after rewriting paths
  in `normalize-fixture-paths`.
- `sha2` / `digest`: source-file hashing for fixture provenance.
- `zip`: inspect ordered runtime and application archives for exact published
  BEAM entries in the offline boot AOT inventory.
- `toml`: read/write `.provenance.toml` and strictly decode the runtime shim
  ledger without adding a serialization model.
- `tempfile`: scratch dirs for the mismatched-module compile path
  and provenance tests.
- `rustix` and `signal-hook` (Unix only): the interrupt reaper. xtask starts
  BEAM emulators that outlive a killed harness, so it needs a real signal
  handler and a process-group kill, neither of which `std` offers. Both are
  safe wrappers; the crate still forbids `unsafe`.
- The pinned OTP toolchain (via `mise`) is a runtime prerequisite for
  the oracle and `gen-fixtures` commands, not a Cargo dependency.
