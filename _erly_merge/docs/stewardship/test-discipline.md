# Test discipline

How tests are written, what they cost, and what they commit to.
The discipline below shows up across `crates/*/tests/`,
`crates/*/src/.../mod tests`, and the differential-oracle
infrastructure that ADR 0008 specifies.

## Real fixtures are the spine

Format and protocol crate tests use real BEAM bytes / real ETF
captures / real distribution recordings, committed as fixtures
under `crates/<name>/tests/fixtures/`. Synthetic data is for
unit-level invariants only.

A test that passes against a synthetic input and would fail
against a real OTP-produced byte stream is worse than no test.
It gives confidence on the exact class of bugs the integration
catches: format-version drift, encoder edge cases, decoder
shape sensitivity, framing quirks. Synthetic inputs have no
mechanism to diverge on these.

Fixture generation is manual: `cargo xtask gen-<crate>-oracle`
or `cargo xtask gen-fixtures` regenerates fixtures from their
sources, against the BEAM-side toolchain pinned in
`mise.toml`. BEAM bytes shift across toolchain versions and we
want committed fixtures stable between runs of `cargo test`.
Run BEAM-dependent regeneration through `mise exec -- cargo
xtask ...`, not a bare `cargo xtask ...`, so any child `erl`,
`escript`, `erlc`, or `elixirc` resolves through the pinned
toolchain rather than an older ambient `PATH` entry.

For format crates whose oracle digests are computed *over* the
fixture binaries (rather than alongside them), the canonical
shape is **two xtask commands**: `gen-<crate>-fixtures` writes
the binary blobs into `tests/fixtures/`, then
`gen-<crate>-oracle` drives the probe over those blobs and
writes the oracle TOML. Both outputs are committed.
`erly-trace-events`, `erly-dets`, `erly-disk-log`, and
`erly-mnesia` follow this shape. The split lets you regenerate
fixtures alone (when the toolchain bumps) without re-running the
probe, and re-run the oracle (when the probe shape evolves)
without disturbing the binary corpus. When fixture and oracle
are genuinely co-derived in one step (no separate probe stage),
a single `gen-<crate>-oracle` is fine -- but if the probe reads
back what the fixture writer just wrote, split.

When a fixture generator drives a real OTP application that
mutates the on-disk shape behind your back (mnesia auto-promotes
DCL to DCD via `ets2dcd` once a threshold trips, for example),
disable the auto-promotion via `application:set_env/3` rather
than working around it. For mnesia specifically, raise
`dump_log_loaded_threshold` and `dump_log_write_threshold` to
a value larger than your fixture's write count so `dump_log/0`
flushes the LATEST.LOG to the DCL without then consolidating
into the DCD. Without this, fixtures meant to exercise the
mid-write recovery path silently end up exercising only the
post-checkpoint path, and the differential oracle has nothing
to catch when the mid-write decoder regresses.

## Source-text fixtures must compile under the pinned toolchain

For crates whose real fixtures are `.erl`, `.ex`, or `.gleam`
source files (erly-edoc, erly-exdoc, erly-behaviours,
erly-project-lock, erly-elixir-quoted, and successors), the
fixture is not "real" unless the Elixir / Erlang / Gleam
compiler accepts it under the `mise.toml`-pinned toolchain.
A fixture that is syntactically valid at the tree-sitter or
abstract-format level but rejected by the compiler exercises a
shape that *cannot occur in production code* -- the scanner is
testing a syntactic vacuum.

`cargo xtask check-fixtures-compile` (wired into `just
preflight`) enforces this contract. The xtask walks
`crates/*/tests/fixtures/`, classifies files by extension,
and dispatches to `mise exec -- erlc` / `elixirc` / `gleam
check` per file. Non-zero exit on any failure. Build artifacts
written into fixture directories are gitignored.

Concrete drift this catches: `erly-exdoc`'s original real
fixture contained `@typedoc 'A charlist alias.'`, which
tree-sitter accepts but `Module.preprocess_doc_meta/4`
rejects in Elixir 1.x. The fixture exercised a shape the
compiler will never emit. The footgun is recorded in
`docs/upstream-footguns.md`; the gate prevents recurrence.

For new source-text-fixture-bearing crates, the v0.1 DoD
should include "fixtures compile under `check-fixtures-compile`."

## Release-time peer matrix

`just preflight` is the normal local gate and runs against the
canonical toolchain from `mise.toml`. `just preflight-matrix` is
the release-readiness gate for the supported peer range named in
`otp-matrix.toml`. It is expected to be slower and is not part of
the per-commit loop.

The matrix gate does not repeat every workspace unit test for
every OTP major. It runs the full canonical preflight once, then
reruns only live OTP-facing test binaries for each `[[erlang]]`
row with `ERLY_OTP_VERSION` set. The selected live lane includes
real OTP peers, the row-pure `erly-erl-rewrite` realfixture
tests, and `erly-otp-harness::compile_and_load` coverage for
the row-aware `erlc` path; synthetic unit tests and committed-
fixture parsers stay in the canonical preflight.

Elixir-dependent form-patch tests are routed separately using
the `fp_elixir_` test-name prefix. Those tests run once per
`[[elixir]]` row with both `ERLY_OTP_VERSION` and
`ERLY_ELIXIR_VERSION` set. Add new Elixir form-patch live tests
under that prefix or the matrix will not exercise the intended
Elixir lane.

## Reproducibility under wall-clock noise

Some BEAM tools record wall-clock measurements as part of
their output: `eprof` captures microsecond timings,
`ttb` / `dbg` traces carry `now()` timestamps, anything
profile-shaped that uses `erlang:monotonic_time` is in the
same family. The bytes those tools write are not byte-stable
across regenerations, even with a fully deterministic
workload, because the timestamps themselves vary.

The reproducibility property ADR 0008 needs is *not* "the
fixture file's bytes are identical between two
regenerations" -- that is impossible for time-based outputs.
The property is "within one
`gen-<crate>-fixtures` + `gen-<crate>-oracle` cycle, the
fixture and the oracle derive from the same
canonical-implementation snapshot, so the parser's reading
of the fixture matches the oracle's reading of the same
underlying state." The two outputs are committed together
and updated together; the diff at regeneration time is
expected to be noisy in time slots and stable in everything
else.

What *must* be reproducible across cycles, even for
time-based fixtures: the structural shape of the output
(field order, separator placement, header values), the
identifiers (MFA strings, table names), and the integer
counts (call counts, object counts). If any of those drift
across cycles, the workload is non-deterministic in a way
that is not load-bearing for the oracle, and that drift
should be eliminated. `erly-eprof` documents this pattern
in its scope doc; future time-based-profiler crates should
adopt the same posture and call it out explicitly.

## Differential testing against OTP

ADR 0008 is the discipline. Format and protocol crates validate
against canonical OTP implementations:

- Encode in Rust, decode with OTP's `binary_to_term/1` (or the
  protocol's canonical decoder); read a BEAM with our parser
  and compare against `beam_lib`'s output.
- For protocols, capture byte streams from a real OTP node
  driven through a hand-coded TCP listener; assert our state
  machine accepts the captures cleanly and produces equivalent
  outputs from equivalent inputs.

Property tests against our own model cannot catch implementation
bias. The oracle is the discipline that catches it. Skipping
the oracle for "property tests cover this" is misframing:
property tests verify internal consistency; the oracle verifies
the canonical wire shape.

Two related rhetorical shortcuts that look reasonable and are
not:

- **"The new shape is structurally the same as an existing
  oracle-covered shape, so we don't need a new scenario."**
  Structural similarity is what motivates *trying* to skip the
  scenario; it is not evidence the wire shape is in fact the
  same. The Wave-1 `_TT` opcode chunk in `erly-erldist`
  reasoned that the eight `_TT` variants were "structural" --
  six opcodes append a trace token to the non-TT tuple, two
  (EXIT_TT op 13, EXIT2_TT op 18) insert it before the reason.
  Round-trip property tests passed because encoder and decoder
  shared the same misreading; fresh-eyes review caught the
  asymmetry against `erl_dist_protocol.md:941,949`. An oracle
  scenario emitting EXIT_TT bytes from OTP would have failed
  the first run.
- **"Both sides round-trip cleanly, so the wire format must be
  right."** This is the same trap from the encode/decode angle:
  a symmetric bug is invisible to a round-trip. The oracle
  reads bytes the implementation did not write.
- **"The oracle scenario decodes cleanly, so the wire shape
  matches what the scope doc claims."** Clean decode means the
  byte stream is parseable, not that every field carries the
  value the scope doc says it should. The Wave-1 `erly-rpc`
  erpc-options chunk passed its oracle scenario for months
  because the structural assertion checked module / function /
  arity / arg-list of the `SpawnRequest`, never the `options`
  field. OTP's `spawn_request/4` BIF strips local-control
  options before they hit the wire (`dist.c:5959`), so the
  scope-doc claim of `[{reply, error_only}, monitor]` was
  wrong about the wire shape; the actual wire is `[monitor]`.
  Round-trip property tests against erly's own model passed
  because encoder and decoder agreed on the wrong shape; the
  oracle's *bytes* were correct but the *assertion* didn't
  inspect the field that diverged. The discipline: **the
  structural assertion in `<crate>_oracle.rs` must inspect
  every field that appears in the scope doc's wire-shape
  block, not just the ones convenient to extract.** If a field
  is named in the scope doc, it is in the assertion. "The
  oracle scenario exists" is necessary but not sufficient;
  what it asserts on is what gets pinned. See
  `docs/upstream-footguns.md` "spawn_request/4 BIF strips
  local-control options before the wire" for the bug that
  earned this entry.
- **"The oracle covers this crate, so the codec is
  differentially tested."** An oracle that only drives the
  *decoder* (feeds OTP-captured bytes into our parser / state
  machine) leaves the *encoder* differentially untested. For a
  crate that emits bytes to OTP -- a protocol crate, or any crate
  that *constructs* wire terms -- the oracle must also exercise
  the encode direction: encode a value with erly and byte-compare
  against OTP's capture of the same value (or, where identity
  fields make byte-equality impractical, canonicalize both sides
  first, as the post-handshake capture path already does). Decode-
  only is ADR-0008-incomplete for a live encoder. This is exactly
  how the `erly-erldist` SEND/REG_SEND `Term::Nil`-vs-`am_Empty`
  and atom-cache eviction-on-collision encoder bugs survived:
  round-trip agreed with itself and the decode-only oracle never
  read erly's *emitted* bytes. The asymmetry matters: a pure
  parser with no encoder (`beam_lib`-style readers, crash-dump /
  profiler decoders) has nothing to encode-test and is not a hole
  -- the rule is about crates that *write* bytes. `erly-erldist`
  (Open Q10) and `erly-rpc` (structural-only encode assertion)
  carry this gap today; both are engineering-bounded on encode-
  side identity canonicalization, not costumes.

The honest reasons to defer an oracle scenario are
engineering-bounded ("OTP no longer emits this opcode at the
emulator level so capturing a fixture requires fabricating
frames in the probe"; "the probe wrapper for this case is the
next chunk's scope"). Both are valid; both are written down
in the scope doc, not inferred at review time.

The discipline catches research-note errors too. During
`erly-ets-snapshot` v0.1 the implementer's research note
described the on-disk header as a "flat alternating
`{k1, v1, k2, v2, ...}` tuple"; the unit tests built around
that claim would have passed; the parser would have shipped
wrong. The real fixture + oracle caught it on the first run --
the actual format is a tuple of 2-tuples
(`list_to_tuple/1` over a proplist of pairs). This is the
canonical example of why a research note is not a substitute
for the oracle: the note is what we *think* the format is;
the oracle is what OTP actually produces. When the two
disagree, the oracle wins.

When a format or protocol crate has no oracle yet, the scope
doc's *Test strategy* section says so explicitly and the *Open
questions* section names what is needed (typically a probe
script and a curated scenario list).

## Discipline survives delegated upstream work

When a sister project's agent is told "if blocked, change the
upstream erly crate directly to unblock," the deliverable still
goes through ADR 0005's per-crate readiness checklist before it
counts as landed. The erly-crashdump expansion driven by
`erly-crashdump-inspector` (the
`docs/design/upstream-wishlist.md` process) shipped on a feature
branch with correct *shape* (term decoder, typed projections,
serde, lazy-parse) but skipped the *discipline*: no scope-doc
update, no oracle digest extension for the new fields, no
real-fixture assertions for the new typed projections, and a
`#![allow(missing_docs)]` shortcut in the term decoder that
would have failed the readiness checklist. The re-landing on
main walked the full checklist per chunk: scope doc updated,
oracle extended, real-fixture assertions added, public items
documented. The
lesson for future delegated upstream work: the unblocking
freedom does not waive the readiness bar. A landed-on-feature-
branch chunk is a draft; main is where the discipline applies.

## When constructed-input tests are acceptable

A constructed-input test that builds the in-memory shape
programmatically (rather than parsing a real fixture) is
acceptable for:

- **Unit-level invariants** that the encoder / decoder never
  produces in interesting variation: bounded-arithmetic edge
  cases, single-tag round-trips, error-variant coverage where
  every variant needs to be reachable.
- **State-machine wiring tests** that need a specific input
  sequence the oracle does not naturally produce.
- **Per-error tests.** One test per error variant, asserting
  that the variant fires under the documented condition.

If a test can run against a real fixture, it does. The bar for
adding a constructed-input test is "what specific invariant does
this exercise that a real fixture cannot exercise cleanly,"
answered concretely.

## Property tests for round-trips

Any encode / decode pair has a round-trip property test: encode
an arbitrary value, decode it, assert equality. Round-trip
property tests are the unit of correctness for serialization
work. A format crate without one is incomplete.

Round-trip generators are crate-local; the `proptest` (or
`quickcheck`) strategies live alongside the test that uses
them. Generators that produce only valid inputs are the
default; generators that produce malformed inputs for
resilience tests are a separate strategy.

## Fuzzing for parsers

Format crates ship fuzz targets at `crates/<name>/fuzz/` with a
corpus seeded from real fixtures. Fuzzing is not a substitute
for the oracle; it catches a different class of bug (shapes the
real-fixture set does not include, parser quirks the corpus
missed). The two disciplines compose.

Fuzzing infrastructure may be deferred from a crate's release
with an explicit engineering reason in the scope doc (see
`scope-and-completeness.md`); "no fuzz infra in the workspace
yet" is acceptable as long as it is the honest reason. Once the
infra lands, the scope doc gets updated.

## Tests as documentation

Tests should read as a story for the next person who opens the
file. A clear setup, an explicit action, and an assertion that
names what is being verified beats a clever expression that
folds the three together.

Test names describe the property under verification, not the
shape (`encodes_atom_table_with_utf8_only`,
`rejects_truncated_dist_frame`,
`rpc_call_envelope_matches_otp_capture`). Not `test_encode_2` or
`atom_test_3`.

## Live tests run by default

Tests that spawn a real OTP node (`realotp.rs`, `realepmd.rs`) self-skip
via `OtpFixture::start`'s `Option` return when the pinned toolchain is
absent. They are NOT `#[ignore]`-gated -- they run as part of
`cargo test --workspace` and `just preflight`. The self-skip path is for
developer environments that have not run `mise install`; CI Docker images
include the pinned toolchain by construction.

The historical `#[ignore]` convention masked a class of wire-shape bugs:
unit tests constructed Term shapes as stand-ins for real OTP replies, and
the realotp tests that would have caught the mismatch never ran in standard
preflight. ADR 0008's "differential testing is not optional" obligation
extends to live-RPC verbs; realotp IS the differential layer for that
surface.

New realotp tests should follow the OtpFixture self-skip pattern:

```rust
let Some(fixture) = OtpFixture::start(&spec) else { return; };
// ... live test body ...
```

Tests that legitimately cannot self-skip (e.g. those that shell out to
`mix`, `rebar3`, or `gleam` with no binary-availability probe) should
carry a `#[ignore]` gate and a comment naming the specific obstruction and
what it would take to remove the gate.

Live tests should bound timing with deadlines, not point sleeps. Per-test
wall-clock varies considerably under workspace-parallel load: many OTP
nodes booting simultaneously contend the loopback and scheduler enough
that an idle-box 200ms heuristic becomes a flake source on busy CI. Wrap
condition checks in a `poll_until` (or an inline deadline loop) with a
budget generous enough to absorb worst-case parallel-load latency.
Likewise: treat all transients during the boot phase as "not yet" --
`NodeDown` AND `RpcTimeout` AND empty-result-set are all structurally
"peer is still booting" until the peer settles.

The same deadline-loop discipline applies to in-process distribution
tests -- real TCP plus threads or tokio tasks plus a timing assertion,
with no OTP node in the loop. A test that asserts on a single `poll()`
call within a short window flakes under workspace-parallel load for the
same reason: scheduling jitter can push the expected event past the
window even though the code is correct. Poll in small slices until a
generous deadline (a few seconds) and assert once the expected event
arrives, rather than asserting on one poll. The assertion stays the same
-- "this event arrives" -- only the patience widens. The first instance
brought to this pattern is `erly-erldist-tls-blocking`'s
`pipelined_bytes_after_handshake_surface_on_initiator_first_poll`.

For `-live` realotp tests the standard pattern is
`OtpFixture::connect_live_with_retry` with a read-only sentinel call
(`info`, `available`, `nodename`, `which_applications`, etc.). The
helper retries through transient NodeDown / RpcTimeout / UnexpectedReply
and returns a live that has already round-tripped one RPC, so the
test's first real call is no longer its first call on the wire. New
`-live` crates should expose a no-op probe method (a zero-side-effect
call like `erlang:node/0`) so realotp tests have a clean sentinel
candidate without needing to invent one from the crate's main surface.

Tests that compose `OtpFixture` setup with mailbox or
`DistConnection` observation -- the erly-node-blocking and erly-trace-blocking
realotp shape, not the BIF-wrapper `-blocking` shape -- can flake under
workspace-parallel load at any stage of the setup (sentinel
registration, RPC, link, observation poll). When the failure
signature is intermittent and non-localised -- different failure
point on each run, passes in isolation -- wrap the entire
setup-and-observe sequence in `erly_otp_harness::try_with_retry`
with a retry-any-error classifier and a small attempt cap (3
is the documented baseline). The closure owns the fixture by
value, so each retry gets a fresh `OtpFixture` and a fresh
`Node`. **Do not wrap pre-emptively.** A wrapped test hides a
deterministic bug as an N-retry timeout; only wrap once the
parallel-load flake signature is confirmed. The canonical
example is `mailbox_exit_noconnection_on_fixture_kill` in
`crates/erly-node-blocking/tests/realotp.rs`. No dedicated helper
exists for this shape -- `try_with_retry` with a
retry-any-error closure is short enough that a wrapper would
hide the decision (which classifier? why?) without saving
meaningful lines.

**Removing an `#[ignore]` is the moment to treat the test as
new code.** A gate that names a specific reason ("intermittent
NodeDown") often hides other reasons that were silently true while
the gate was in place: a `kill()` that returned `Refused` without
actually killing, an `assert!()` that didn't match observed OTP
behaviour, a `255` integer literal silently truncated. When a
previously-gated test starts failing, **the first failure is fresh
evidence, not the prior gate-reason re-asserting itself**. Read it
as if you'd never seen the test before; do not assume the surface
explanation. Three such cases surfaced during the un-`#[ignore]`
sweep: epmd-blocking's `poll_alive_detects_daemon_close` (KILL_REQ
refused while a node was registered), sys-blocking's `log(_, Get)`
assertion (asserted `Events(_)` but OTP 28 returns `Ok` against
code_server's hand-rolled receive loop), and several `EprofScope::All`
tests (the variant literally encodes empty rootset, traces zero
processes). Each was passing for the wrong reason under the gate.

**Diagnostic comments on `#[ignore]` need a standalone
reproduction.** Twice now an `#[ignore = "OTP X hangs because
Y"]` comment has been recorded as authoritative without
independent verification, and twice the named mechanism turned
out to be wrong. The `process_info_responder_supported_key`
case attributed a flake to "rex `features_request` prelude"
when the actual cause was OTP 25+ routing `rpc:call` through
`spawn_request` rather than rex. The eprof/fprof
`io:format`-dual-write-blocks-on-`-noshell` case attributed
the hang to user_drv blocking when the actual cause was
erly-side: bare `Rpc::call` plants a synthesised pid in the
Gleader slot and never replies to `MONITOR_P` against it, so
OTP's `io.erl:1667-1685` execute_request -- which monitors
the group_leader before sending the io_request -- blocks
forever waiting for a `DOWN` that never fires. **When writing
an `#[ignore]` reason that asserts a mechanism, reproduce it
standalone first.** A minimal erl/escript script that
triggers the same hang outside erly's call path is the bar.
"It hangs when called from erly" is a symptom, not a
mechanism; the diagnosis that lands in the gate must survive
divorced from erly's specific call shape.

## Slow tests are slow code

Tests are not allowed to be slow. If a test is slow, the
underlying code path is usually slow in production too. Speed
up the code; do not accept the slow test. A 3-second test in
`cargo test --workspace` is a regression in the architecture,
not a test-harness limitation.

Differential-oracle tests that spin up a real OTP node are the
documented exception. They self-skip when the toolchain is absent and run
end-to-end in standard preflight when the toolchain is present.

## Failing test before fix

For a bug fix, write the failing test first when possible. A
test added alongside the fix that would have passed without the
fix proves nothing about the bug. The failing test is the
definition of done.

Each regression test is verified to fire when the corresponding
fix is reverted, before the fix lands. This is documented in
the loop's reflection step.

Exceptions: refactors with no behaviour change (the existing
suite is the regression net) and new features where the test
and the implementation arrive together.

## Implications for triage

- A bug fix that arrives without a regression test is
  incomplete. The test is the contract that prevents the bug
  from coming back, not a documentation gesture.
- "Let's mock OTP for speed" proposals are declined. The
  oracle's value is exactly that it does *not* mock OTP.
- "Let's skip the oracle, our property tests cover it" is
  declined for format and protocol crates. ADR 0008.
- Coverage as a percentage is a non-goal
  (`goals-and-non-goals.md`). Coverage of real surfaces is
  what matters; the oracle and round-trip property tests
  produce it.
- Tests that depend on toolchain-specific BEAM bytes are
  flagged with a comment so a future agent knows to re-run
  fixture generation rather than chase a phantom regression
  after a `mise.toml` bump.

### Async testing discipline

Async public APIs add three test categories beyond the
existing sync discipline:

1. **Cancellation-state-safety tests.** Each public async
   method gets a test that drops the future at each await
   point and asserts post-drop state is consistent.
2. **Sibling-equivalence oracle (optional, recommended).**
   For capabilities that have both `-blocking` and `-tokio`
   clients, the wire envelopes produced by both should be
   byte-identical for the same logical call. A sibling-
   equivalence test runs both clients against the same
   `OtpFixture` and compares wire traces.
3. **MockAsyncAdapter coverage.** `erly-otp-harness` gains
   a `MockAsyncAdapter` behind a `mock-tokio` feature for
   unit tests of `-tokio` clients.

These are additive to ADR 0008's differential-oracle
discipline; the codec's oracle is inherited by both clients
per ADR 0016.
