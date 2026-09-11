# DREAM task runner
#
# Tiers. Each answers one question, and `just preflight` composes them.
#
# `just integrity` -- are the repo's cross-cutting invariants intact? Layer
#                     rules, version stamps, BIF duplicates, shim and
#                     process-exit callers, toolchain resolution, compat
#                     matrix, doc links and style, surface inventory, fixture
#                     provenance, trace oracle. Seconds for the whole set, and
#                     it runs FIRST everywhere -- it used to run last, which
#                     made a broken doc link a 36-minute discovery.
# `just corpus`    -- does DREAM behave the way the upstream project's own test
#                     suite says? Per-case verdicts against a committed
#                     baseline. `just corpus-regen SUITE` re-records one.
#
# `just gate`      -- fast pre-commit check: the integrity tier plus
#                     formatting, clippy, the skewed-feature composition,
#                     generated-surface and cross-crate schema checks,
#                     agent-pool cache relocation, standalone Rust consumers,
#                     and native SDK lints.
# `just check`     -- gate + fast tests (lib + integration). Catches
#                     test regressions on the local-commit workflow
#                     without the full preflight overhead (~10s).
# `just preflight` -- full local CI sweep. Covers fmt, build, clippy,
#                     strict pinned-tool, offline Hex fixture, and PTY
#                     prerequisites, nextest +
#                     doctests, launcher compatibility differential, and
#                     the full `just gate` integrity set (check-layers,
#                     check-bif-duplicates, check-shim-callers,
#                     check-runtime-shims, check-facade-aliases,
#                     check-compat-matrix, surface inventory, fixture and trace
#                     checks, external Rust consumers, and native SDK lints),
#                     plus the default-off term-heap kernel migration matrix.
#                     Run before push
#                     or when in doubt. Delegates to
#                     `cargo xtask preflight`.
# `just plt-check`: explicit release/nightly full DREAM-built PLT
#                     dialyzer check. Too slow for routine preflight.
# `just check-layers` -- layer rule only.
# `just check-feature-skew` -- compile the skewed feature compositions a real
#                     consumer requests; unified builds cannot express them.
# `just fmt`       -- format the workspace.
# `just fmt-check` -- fmt-check only (subset of `just gate`).
# `just lint`      -- clippy `-D warnings` only (subset of `just gate`).
# `just acceptance-test <binary> [filter]` -- run one acceptance test binary
#                     against freshly built runtime and Phoenix artifacts.
# `just check-sdk-consumer` -- compile the standalone Rust consumer fixtures.
# `just term-heap-kernel-matrix` -- the default-off term-kernel migration
#                     composition, which no other recipe compiles.
# `just supervised-counter` -- assemble and test the Elixir supervision example.
# `just native-extension` -- assemble and run the BIF/resource/config example.
# `just ported-nif` -- compare a Rustler NIF with its DREAM-native port.
# `just gleam-interop` -- assemble, run, and recompile the Gleam and Rust example.
# `just compat-cli` -- compare launcher help, version, status, and streams with
#                     the OTP and Elixir tools selected by mise.
# `just native-boundary-bench` -- release-profile codec and process-home
#                     measurements through the public Rust facade.

# Tests assemble sizeable runtimes and exercise external BEAM tools. Keep their
# temporary files beside the current worktree's on-disk Cargo target: /tmp is a
# RAM-backed tmpfs on development hosts, so leaked or interrupted test scratch
# space there consumes memory. A target refresh now reclaims both artifacts and
# abandoned scratch directories.
export TMPDIR := `bash scripts/cargo-tmp-dir.sh`

# Default recipe -- list recipes when `just` is invoked with no args.
default:
    @just --list

# Agent-pool slots must build into their stable external per-slot target. A
# rebase can silently restore the committed alias-only Cargo config; catch that
# before the first Cargo command creates a large in-worktree target directory.
[private]
_guard-cargo-target:
    bash scripts/check-worktree-cargo-target.sh

# The integrity tier: cross-cutting repo invariants, seconds for the whole set.
#
# Split out as its own entry point because it answers a question that depends on
# nothing else -- run it first and a broken doc link or stale version stamp
# costs seconds instead of surfacing after a full build and test sweep.
integrity: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    # `integrity-core` is a STEP rather than a dependency: a just dependency
    # runs before the body and aborts it, so one red invariant used to hide
    # everything below it. As a step its failure is recorded and the sweep
    # continues.
    sweep_step "integrity-core" 'just integrity-core'
    # Expected-red until every corpus suite has a baseline. It runs last
    # because that is the honest reading order, no longer because ordering is
    # what keeps it from masking the checks above -- the sweep does that now.
    sweep_step "corpus coverage" 'cargo xtask corpus-coverage --check'
    # Also expected-red: a re-record stamps `UNCLASSIFIED` on every new
    # divergence, which is the honest default, and the recorded backlog is not
    # classified yet. Reads only the committed baselines -- no corpus checkout,
    # no toolchain, no network -- so it costs seconds whenever somebody wants
    # the current count.
    sweep_step "corpus classification" 'cargo xtask check-corpus-classification'
    sweep_report "integrity"

# Every integrity invariant that is expected to PASS today. `gate` runs this
# rather than `integrity` so the expected-red coverage stages stay out of the
# pre-commit answer.
integrity-core: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    sweep_step "layers"                'cargo xtask check-layers'
    sweep_step "version stamps"        'cargo xtask check-version-stamps'
    sweep_step "ecosystem anchors"     'cargo xtask check-ecosystem-anchors'
    sweep_step "corpus status"         'cargo xtask corpus-status --check'
    sweep_step "BIF duplicates"        'cargo xtask check-bif-duplicates'
    sweep_step "shim callers"          'cargo xtask check-shim-callers'
    sweep_step "runtime shims"         'cargo xtask check-runtime-shims'
    sweep_step "Slice 5b profile censuses" 'cargo xtask check-slice-5b-census'
    sweep_step "facade aliases"        'cargo xtask check-facade-aliases'
    sweep_step "process-exit callers"  'cargo xtask check-process-exit-callers'
    sweep_step "test deadlines"        'cargo xtask check-test-deadlines'
    sweep_step "toolchain resolution"  'cargo xtask check-toolchain-resolution'
    sweep_step "build locks"           'cargo xtask check-build-locks'
    sweep_step "compat matrix"         'cargo xtask check-compat-matrix'
    sweep_step "doc links"             'cargo xtask check-doc-links'
    sweep_step "doc style"             'cargo xtask check-doc-style'
    sweep_step "surface inventory"     'cargo xtask surface-inventory'
    sweep_step "fixture provenance"    'cargo xtask check-fixture-provenance'
    sweep_step "trace oracle"          'cargo xtask check-trace-oracle'
    sweep_report "integrity-core"

# The conformance corpus tier: does DREAM behave the way the upstream project's
# own suite says it should? Compares per-case verdicts against the committed
# baseline; `just corpus-regen SUITE` re-records one deliberately.
# Run an ecosystem package's own test suite on both engines.
#
# Explicitly triggered: never part of `gate` or `preflight`. These suites are
# heavier than the corpus tier and several bind ports, so they run on their own
# cadence. With no PKG, runs every package in `ecosystem-matrix.toml`.
# With SEL, runs only that part of the package -- for `exunit-mix` a test path
# with an optional `:line`, exactly as `mix test` takes it. Whole-package runs
# are minutes long and rebuild native crates, so chasing one failure should not
# mean re-running everything.
ecosystem PKG="" SEL="": _guard-cargo-target
    cargo xtask ecosystem run {{PKG}} {{SEL}}

# List the ecosystem packages; with PKG, list what a selector can name inside it.
ecosystem-list PKG="":
    cargo xtask ecosystem list {{PKG}}

# Verify EVERY committed baseline, several at a time.
#
# The recurring operation: re-running the whole corpus is how a regression is
# caught, and one suite at a time wastes most of the machine. JOBS defaults to
# half the cores, capped -- headroom on purpose, because timetrap-marginal
# suites are decided by load rather than by cores.
corpus-all JOBS="" ONLY="": _guard-cargo-target
    cargo xtask corpus-run-all {{ if JOBS != "" { "--jobs " + JOBS } else { "" } }} {{ if ONLY != "" { "--only " + ONLY } else { "" } }}

# Record a baseline for every corpus suite that has none, several at a time.
corpus-harvest JOBS="" ONLY="": _guard-cargo-target
    cargo xtask corpus-regen-all {{ if JOBS != "" { "--jobs " + JOBS } else { "" } }} {{ if ONLY != "" { "--only " + ONLY } else { "" } }}

# Re-record EVERY baseline, not only the missing ones. For a change that moves
# the oracle rather than DREAM -- a harness repair, an OTP pin bump -- where
# `corpus-all` compares only DREAM's column and cannot see C BEAM's move.
corpus-rerecord JOBS="" ONLY="": _guard-cargo-target
    cargo xtask corpus-regen-all --rerecord {{ if JOBS != "" { "--jobs " + JOBS } else { "" } }} {{ if ONLY != "" { "--only " + ONLY } else { "" } }}

corpus SUITE="lists_SUITE": _guard-cargo-target
    cargo xtask corpus run {{SUITE}}

corpus-regen SUITE="lists_SUITE": _guard-cargo-target
    cargo xtask corpus regen {{SUITE}}

# Fast pre-commit gate. Keep this list in sync with xtask preflight.
#
# Every step runs even after one fails, and the failures are listed together at
# the end (see `scripts/sweep.sh`). A gate is a diagnosis, not a tripwire: it is
# read to find out what the tree needs, and stopping at the first red answered
# that one step at a time. `_guard-cargo-target` stays a DEPENDENCY rather than
# a step, because it is the one check whose failure must stop everything -- a
# wrong Cargo target dir means the next command writes tens of gigabytes into
# the worktree.
gate: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    sweep_step "agent-pool relocated cache" 'bash scripts/test-agent-pool-relocated-cache.sh'
    sweep_step "integrity-core" 'just integrity-core'
    sweep_step "process-density harness tests" 'python3 -B -m unittest scripts/test_perf_process_density.py'
    sweep_step "formatting" 'cargo fmt --check --all'
    sweep_step "clippy (workspace)" 'cargo clippy --workspace --all-targets -- -D warnings'
    sweep_step "boot-image schema golden" 'cargo test -p dreamvm-boot-image --test envelope canonical_permutations_match_golden_and_lookup_is_bounded -- --exact'
    # Immediately after the unified clippy, because that clippy is the reason
    # this stage exists: `--workspace` UNIFIES features, so a crate and its
    # dependency always agree about a same-named feature and the skew cannot
    # arise. One shipped consumer does request a skew, and the last one cost 23
    # red dreamvm-cli tests that only preflight's nextest stage could see.
    # Cheap here because the clippy above already compiled everything else:
    # ~8s after a real edit, ~0.2s with nothing to redo.
    sweep_step "feature skew" 'cargo xtask check-feature-skew'
    sweep_step "clippy (rustler serde)" 'cargo clippy -p rustler --features serde --all-targets -- -D warnings'
    # Bin targets are doc-linted in their own pass, before the lib pass. Doing
    # both in one invocation trips cargo issue 6313: `dreamvm-cli`'s `dreamvm`
    # bin renders to the same doc path as the `dreamvm` facade lib, and cargo
    # warns about the collision. Splitting the passes silences that, and running
    # the lib pass last leaves the facade crate's page on disk for anyone who
    # browses the rendered output.
    sweep_step "rustdoc (bins)" 'cargo --config '"'"'build.rustdocflags=["-D","warnings"]'"'"' doc --workspace --bins --no-deps'
    sweep_step "rustdoc (libs)" 'cargo --config '"'"'build.rustdocflags=["-D","warnings"]'"'"' doc --workspace --lib --no-deps'
    sweep_step "rustdoc (rustler serde)" 'cargo --config '"'"'build.rustdocflags=["-D","warnings"]'"'"' doc -p rustler --features serde --lib --no-deps'
    sweep_step "rustler nif_ui" 'cargo test -p rustler --test nif_ui --no-fail-fast'
    sweep_step "rustler serde tests" 'cargo test -p rustler --features serde --no-fail-fast'
    sweep_step "SDK consumers" 'cargo xtask check-sdk-consumer'
    sweep_step "native boundary bench smoke" 'cargo test --benches -p dreamvm-native --no-fail-fast'
    sweep_step "native SDK lints" 'cargo run --quiet -p dreamvm-cli -- lint --deny-lints examples/calling-beam/src examples/calling-beam/tests examples/embedded-elixir/src examples/embedded-elixir/tests examples/embedded-rules/src examples/embedded-rules/tests examples/erlang-interop/native/counter/src examples/gleam-interop/native/counter/src examples/interop-testing/src examples/interop-testing/tests examples/native-counter/src examples/native-extension/native/extension/src examples/native-supervision/src examples/ported-nif/native/dream/src examples/process-homes/src examples/supervised-counter/native/counter/src examples/tokio-host/src tests/external-consumers/native-sdk/src'
    # Last because that is the honest reading order. It is expected to fail
    # until every corpus suite has a baseline, and it no longer has to be last
    # to avoid masking: the sweep reports it alongside whatever else broke.
    sweep_step "corpus coverage" 'cargo xtask corpus-coverage --check'
    sweep_report "gate"

# Pre-commit + fast tests. Adds `cargo test --lib --tests` to `just gate`
# so a BIF / registry / IR change that breaks an existing unit or integration
# test surfaces on commit instead of on push. Doctests + the slow JIT unsafe
# test are left to `just preflight`; the resulting recipe is ~10s on a warm
# cache.
#
# `gate` is a step rather than a dependency so a red gate still leaves you the
# test result, and `--no-fail-fast` is on the cargo run for the same reason it
# is the nextest default here: without it the FIRST failing test binary cancels
# the remaining several hundred.
check: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    sweep_step "gate" 'just gate'
    sweep_step "tests (lib + integration)" 'cargo test --workspace --lib --tests --no-fail-fast --quiet'
    sweep_report "check"

# Full local CI sweep. Missing lock-pinned Mix dependencies are prepared before
# required release dependencies are checked; unavailable pinned tools or Unix
# PTY support fail rather than silently reducing coverage.
preflight: _guard-cargo-target
    cargo xtask preflight

# Release/nightly dialyzer PLT gate. Builds an erts classic PLT on DREAM,
# verifies OTP can read it, and compares DREAM-vs-OTP analysis output using
# that DREAM-built PLT. This takes several minutes and is intentionally ignored
# by the default nextest/preflight suite.
plt-check: _guard-cargo-target
    cargo nextest run -p dreamvm-cli --test dream_dialyzer_diff dream_built_plt_matches_otp_analysis --run-ignored only --test-threads=1

# Layer rule only.
check-layers: _guard-cargo-target
    cargo xtask check-layers

# Skewed feature compositions only.
#
# Compiles a crate while a dependency's same-named feature is on and its own is
# off -- the one shape a `--workspace` build can never produce, because
# unification turns both copies on together. Run it directly when changing an
# item whose shape sits behind a feature that more than one crate forwards.
check-feature-skew: _guard-cargo-target
    cargo xtask check-feature-skew

# Corpus classification only. Expected-red today, so `gate` and `preflight`
# leave it out; run it directly to see what is still UNCLASSIFIED.
check-corpus-classification: _guard-cargo-target
    cargo xtask check-corpus-classification

# Temporary term-kernel build-authority and safe object-emission matrix.
#
# Part of `preflight`, not of `gate`. `term-heap-kernel-migration` is
# default-off and refuses to coexist with the shipped `unsafe-arena` heap
# authority, so every other recipe here compiles the workspace without it and
# the feature-gated code across six crates rots unnoticed -- which it did. The
# composition is its own feature unification: about 2m45s cold, ~11s warm,
# which is preflight-sized rather than gate-sized. Run it directly when
# touching anything behind the feature.
term-heap-kernel-matrix: _guard-cargo-target
    bash scripts/check-term-heap-kernel-matrix.sh

# Format the workspace.
fmt:
    cargo fmt --all

# Fmt-check only.
fmt-check:
    cargo fmt --check --all

# Clippy `-D warnings` only.
lint: _guard-cargo-target
    cargo clippy --workspace --all-targets -- -D warnings

# Compile true external consumers and run the standalone SDK example. Their
# manifests deliberately cannot see the root workspace's direct dependencies.
check-sdk-consumer: _guard-cargo-target
    cargo xtask check-sdk-consumer

# Assemble and test the Mix supervision example (slow; preflight only).
supervised-counter: _guard-cargo-target
    cargo xtask check-supervised-counter

# Assemble the Erlang and Rust example, then check source-free execution and
# two development recompiles through the assembled runtime (slow; preflight only).
erlang-interop: _guard-cargo-target
    cargo xtask check-erlang-interop

# Assemble and test the BEAM-callable Rust BIF/resource example (slow; preflight only).
native-extension: _guard-cargo-target
    cargo xtask check-native-extension

# Compare one NIF wrapper on stock BEAM/Rustler and DREAM (slow; preflight only).
ported-nif: _guard-cargo-target
    cargo xtask check-ported-nif

# Assemble the Gleam and Rust example, then check source-free execution and two
# development recompiles using the assembled executable's BEAM tools (slow;
# preflight only).
gleam-interop: _guard-cargo-target
    cargo xtask check-gleam-interop

# Strict launcher differentials. Unlike the embedded-runtime tests, these need
# the pinned OTP, Elixir, and Gleam development tools installed through mise.
# The controlling-PTY IEx test runs here instead of parallel nextest because it
# boots both the reference VM and DREAM and is sensitive to host contention.
compat-cli: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    sweep_step "launcher compatibility" 'cargo test -p dreamvm-cli --test integration compatibility_ --no-fail-fast -- --ignored --nocapture --test-threads=1'
    sweep_step "interactive IEx Ctrl+C" 'cargo test -p dreamvm-cli --test dream_iex_ctrlc_break_diff iex_ctrlc_raises_break_menu_and_a_halts --no-fail-fast -- --ignored --exact --nocapture --test-threads=1'
    sweep_report "compat-cli"

# Measure the maintained Rust/BEAM boundary matrix. Criterion builds with the
# optimized bench profile. VM boot and service spawn are outside timed regions;
# see docs/reference/rust-sdk/performance.md for the complete comparison boundary.
native-boundary-bench: _guard-cargo-target
    cargo bench -p dreamvm-native --bench native_boundary

# Run the full test suite.
#
# `--no-fail-fast` for the same reason it is the nextest default here: without
# it the first failing test binary cancels the several hundred behind it, and
# what comes back is one failure rather than the state of the tree.
test: _guard-cargo-target
    cargo test --workspace --no-fail-fast

# DREAM-vs-C-BEAM wall-clock perf oracle (manual; NOT in preflight/CI).
#
# Runs identical Erlang workloads (ring, sieve, factorial) through DREAM's
# non-interactive `dream run` path and the mise-pinned `erl`, subtracts
# each VM's start-up floor, and prints the startup-subtracted compute ratio.
# Builds the release
# `dreamvm-cli` first. Like the criterion benches, this is a measurement tool,
# not a gate -- it spawns an external OTP toolchain and takes tens of seconds.
# Env knobs: REPS (median over N, default 7), WARMUP, BAR, DREAM_BIN, FIXTURES.
# See scripts/perf-throughput.sh header + docs/perf/status.md.
perf-throughput: _guard-cargo-target
    bash scripts/perf-throughput.sh

# Measure idle-process memory density with the same committed BEAM on DREAM
# and the mise-pinned, single-scheduler OTP runtime. The harness alternates
# runtime order, uses each subject's initial zero-worker state as its same-PID
# baseline, gates bounded increments against current host and every visible
# cgroup ancestor, and emits one versioned JSON packet. This is maintainer
# evidence, not a gate.
# See docs/perf/README.md for the sampling and safety boundaries.
perf-process-density: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    python3 scripts/perf-process-density.py

# Exercise the process-density packet, /proc and cgroup parsers, bounded
# readiness contract, cleanup, pairing, and signed marginal arithmetic.
test-perf-process-density:
    python3 -B -m unittest scripts/test_perf_process_density.py

# Run the release-binary DREAM/OTP density smoke. This remains separate from
# ordinary gates because it starts both runtimes and requires a release build.
test-perf-process-density-integration: _guard-cargo-target
    python3 -B -m unittest scripts/test_perf_process_density_integration.py

# Measure the internal generated-executable AOT boundary through the production
# `dreamvm build --eject` path. This is maintainer evidence, not a public AOT
# workflow. See docs/perf/aot-generated-measurement.md.
perf-aot-generated: _guard-cargo-target
    python3 scripts/perf-aot-generated.py

# Measure generated AOT loading and JIT ownership across several embedded VMs.
# The default is a smoke-sized N=1 matrix. Retained evidence must request its
# VM populations and repetitions explicitly; see the runbook.
perf-aot-multivm: _guard-cargo-target
    python3 scripts/perf-aot-multivm.py

# Check the maintained EEx compiler fixture's zero and scaled correctness
# boundaries plus the macro sampler's shell syntax. This is a focused fixture
# check, not a performance run.
test-perf-compiler-fixtures:
    bash scripts/test-perf-compiler-fixtures.sh

# Provision the acceptance app's pinned language tools and source-backed build
# tree. Release Tokenboard scenarios compile and embed the same locked project
# through `dreamvm build`; VM-focused tests and `acceptance-test-dev` use this
# gitignored `_build/.../lib/*/ebin` tree for their shorter edit loop.
acceptance-fixtures:
    mise install
    cd acceptance/phoenix_app && mise exec -- mix local.hex --force --if-missing
    cd acceptance/phoenix_app && mise exec -- mix local.rebar --force --if-missing
    cd acceptance/phoenix_app && mise exec -- mix deps.get
    cd acceptance/phoenix_app && mise exec -- mix hex.audit
    # Force-recompile every dep before the app so each dep's
    # `_build/<env>/lib/<app>/priv` symlink is (re)created. LiveDashboard's
    # `controllers/assets.ex` does a compile-time `File.read!` of
    # phoenix.js / phoenix_html.js / phoenix_live_view.js from those priv dirs;
    # on a CACHED `_build` only the changed dep recompiles, so unchanged
    # asset-providing deps keep a stale `_build` dir with no priv symlink and
    # `mix compile` fails ENOENT. Force-all is safe here: this is the rare
    # one-time fixture-build step, not a per-commit gate.
    cd acceptance/phoenix_app && MIX_ENV=prod mise exec -- mix deps.compile --force
    cd acceptance/phoenix_app && MIX_ENV=prod mise exec -- mix compile
    @echo "Built acceptance app ebin under acceptance/phoenix_app/_build/"

# Build and install DREAM into ~/.local/share/dream/<vsn>/ (OTP-compatible FHS
# layout with bin/dreamvm, DREAM compatibility links, an external-EPMD shim,
# and erts-<vsn>/bin/ symlinks).
# Requires a prior release build; builds it first if not present.
#
# After install, add ~/.local/share/dream/<vsn>/bin to PATH to use `erl` as
# the DREAM binary.  Mix release boot scripts resolve $ROOTDIR from the
# installed tree. See `docs/guides/install.md` "OTP-style release tree".
install: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    cargo xtask install

# Remove stale agent worktrees whose commits are all in main + their /tmp caches.
# Prints a per-worktree status line and a final "Pruned N / freed ~K MB" summary.
# Always run `just prune-worktrees-dry` first to confirm the hit set.
prune-worktrees: _guard-cargo-target
    cargo xtask prune-worktrees --keep-current

# Dry-run version: shows what would be pruned without deleting anything.
prune-worktrees-dry: _guard-cargo-target
    cargo xtask prune-worktrees --dry-run --keep-current

# Prepare the release binaries and BEAM application used by the whole-system
# acceptance tests. The suite uses private EPMD instances and ephemeral ports,
# but remains separate from `just preflight` because it starts real services
# and takes substantially longer than the normal edit loop.
_acceptance-runtime: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    target_dir="$(bash scripts/cargo-target-dir.sh)"; "$target_dir/release/dreamvm" build --manifest acceptance/tokenboard.dream.build.toml --locked --output "$target_dir/release/dreamvm-tokenboard"

# Assemble the changed native component used by the three-node rolling
# replacement. It embeds the same locked Phoenix application, but compiles the
# Tokenboard crate with its rule-1.3 feature.
_acceptance-rollout-runtime: _acceptance-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; "$target_dir/release/dreamvm" build --manifest acceptance/tokenboard-v2.dream.build.toml --locked --output "$target_dir/release/dreamvm-tokenboard-v2"

# Prepare the source-backed Tokenboard development runtime. Unlike the release
# acceptance path above, this executable deliberately omits the Phoenix bundle
# and loads the freshly compiled Mix tree from `[code].paths`.
_acceptance-dev-runtime: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    target_dir="$(bash scripts/cargo-target-dir.sh)"; "$target_dir/release/dreamvm" build --manifest acceptance/tokenboard-dev.dream.build.toml --locked --output "$target_dir/release/dreamvm-tokenboard-dev"
    # Recompile the acceptance app's prod ebin so the harness never boots a
    # stale `.beam` (deps are the one-time `acceptance-fixtures` prereq; this
    # `mix compile` is fast when up-to-date and needs no network). Without it,
    # editing `phoenix_app/lib` without re-running `acceptance-fixtures` leaves
    # the harness serving an old beam -- e.g. a new `handle_event` clause is
    # absent, so the LV crashes FunctionClauseError and the test times out.
    cd acceptance/phoenix_app && MIX_ENV=prod mise exec -- mix compile

# Run one acceptance test binary without risking stale release or Phoenix
# artifacts. `filter` is optional; an empty filter runs the whole test binary.
# Example:
#   just acceptance-test tokenboard_native_gen_call
acceptance-test test filter="": _acceptance-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAM_ACCEPTANCE_STRICT=1 DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test "{{ test }}" "{{ filter }}" -- --test-threads=1 --nocapture

# Run one Tokenboard test against loose Mix output for a shorter Elixir source
# edit loop. Release acceptance uses `acceptance-test` and the embedded bundle.
acceptance-test-dev test filter="": _acceptance-dev-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAM_ACCEPTANCE_STRICT=1 DREAM_ACCEPTANCE_APP_SOURCE=filesystem DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard-dev" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test "{{ test }}" "{{ filter }}" -- --test-threads=1 --nocapture

# Run the uninterrupted three-node native rollout against both assembled
# Tokenboard artifacts.
acceptance-tokenboard-rollout: _acceptance-rollout-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAM_ACCEPTANCE_STRICT=1 DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" DREAM_ACCEPTANCE_UPDATED_BIN="$target_dir/release/dreamvm-tokenboard-v2" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test tokenboard_rollout -- --test-threads=1 --nocapture

acceptance: _acceptance-rollout-runtime _acceptance-dev-runtime
    DREAM_ACCEPTANCE_STRICT=1 bash scripts/strict-test.sh just _acceptance-suite

# Prove that Phoenix.CodeReloader recompiles changed Elixir through the
# assembled application's Mix command before serving the next request.
acceptance-phoenix-reload: _acceptance-dev-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAM_ACCEPTANCE_STRICT=1 DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard-dev" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test phoenix_code_reload -- --test-threads=1 --nocapture

_acceptance-suite:
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    # Every step runs even after one fails. This suite is where truncation cost
    # the most: roughly three dozen single-target `cargo test` lines, each of
    # which assembles or boots a real runtime, so a stop at step 4 threw away
    # most of an hour's worth of evidence and answered one question. Each test
    # takes a private EPMD instance and ephemeral ports, so continuing past a
    # failure does not contaminate the steps behind it.
    #
    # `target_dir` is resolved ONCE here instead of per line: it shells out to
    # `cargo metadata`, and fourteen lines were each paying for it.
    export target_dir="$(bash scripts/cargo-target-dir.sh)"
    sweep_step "phoenix code reload" 'DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard-dev" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test phoenix_code_reload --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "cluster" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test cluster --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "multi-peer remote monitor" 'cargo test -p dreamvm-acceptance --test multi_peer_remote_monitor --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "channels" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test channels --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "liveview wire" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test liveview_wire --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "liveview deep wire" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test liveview_deep_wire --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "phoenix features" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test phoenix_features --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "http2" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test http2 --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "live dashboard OS data" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test live_dashboard_os_data --no-fail-fast -- --show-output --test-threads=1'
    # Tokenboard drives each Rust/BEAM seam through real LiveView handlers. The
    # release suite uses only the Phoenix application embedded in the binary.
    sweep_step "tokenboard seams" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_seams --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "tokenboard native gen_server" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_native_gen_server --no-fail-fast -- --show-output --test-threads=1'
    # Scheduler-owned fiber call and timeout behavior.
    sweep_step "tokenboard native gen_call" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_native_gen_call --no-fail-fast -- --show-output --test-threads=1'
    # Typed inline import and suspend rejection.
    sweep_step "tokenboard imports" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_imports --no-fail-fast -- --show-output --test-threads=1'
    # Rust-armed send_after and gen-server receive timeout.
    sweep_step "tokenboard timers" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_timers --no-fail-fast -- --show-output --test-threads=1'
    # Native, resource, and build information rendered through LiveView.
    sweep_step "tokenboard observability" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_observability --no-fail-fast -- --show-output --test-threads=1'
    # The Rust LiveView vertical: the dreamvm-tokenboard-liveview counter view
    # mounted at /counter through the DREAM-shipped adapter (mount, heex! diff,
    # client event, server-push tick).
    sweep_step "tokenboard rust liveview" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_rust_liveview --no-fail-fast -- --show-output --test-threads=1'
    # Run fiber changes against a debug daemon at least once so hard scheduler
    # thread-affinity checks remain active:
    #
    #   cargo build -p dreamvm-cli   # debug
    #   DREAM_CLI_BIN=<target>/debug/dreamvm RUSTFLAGS="--cfg acceptance" \
    #     cargo test -p dreamvm-acceptance --test tokenboard_fiber_tier
    #
    sweep_step "tokenboard fiber tier" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_fiber_tier --no-fail-fast -- --show-output --test-threads=1'
    # One uninterrupted three-node process rollout: crash a node, replace it
    # with the separately assembled native rule, and prove survivor state plus
    # cross-node service continuity.
    sweep_step "tokenboard rollout" 'DREAM_ACCEPTANCE_APP_SOURCE=bundle DREAM_CLI_BIN="$target_dir/release/dreamvm-tokenboard" DREAM_ACCEPTANCE_UPDATED_BIN="$target_dir/release/dreamvm-tokenboard-v2" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test tokenboard_rollout --no-fail-fast -- --show-output --test-threads=1'
    # Daemon-spawn / OTP-oracle tests are ignored in the default Cargo run to
    # avoid parallel-load flakes. Run them serially and expose their output so
    # the strict wrapper can reject an internal skip.
    sweep_step "build application bundle" 'cargo test -p dreamvm-cli --test dream_build_application_bundle --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build child tools" 'cargo test -p dreamvm-cli --test dream_build_child_tools --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build mix producer" 'cargo test -p dreamvm-cli --test dream_build_mix_producer --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build beam projects" 'cargo test -p dreamvm-cli --test dream_build_beam_projects --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build runtime profiles" 'cargo test -p dreamvm-cli --test dream_build_runtime_profiles --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "erl smoke" 'cargo test -p dreamvm-cli --test dream_erl_smoke --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "application crash node-down differential" 'cargo test -p dreamvm-cli --test dream_application_crash_node_down_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "dets advanced differential" 'cargo test -p dreamvm-cli --test dream_dets_advanced_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "dets dirty recovery differential" 'cargo test -p dreamvm-cli --test dream_dets_integrity_diff --no-fail-fast -- dream_dets_dirty_recovery_matches_otp --ignored --show-output --test-threads=1'
    sweep_step "dist BIF differential" 'cargo test -p dreamvm-cli --test dream_dist_bif_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "erl eval differential" 'cargo test -p dreamvm-cli --test dream_erl_eval_diff --no-fail-fast -- dream_erl_eval_values_match_otp --ignored --show-output --test-threads=1'
    sweep_step "profiler trace differential" 'cargo test -p dreamvm-cli --test dream_profiler_trace_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "logger surface differential" 'cargo test -p dreamvm-cli --test dream_logger_surface_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "logger handler runtime differential" 'cargo test -p dreamvm-cli --test dream_logger_handler_runtime_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "logger internals differential" 'cargo test -p dreamvm-cli --test dream_logger_internals_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "mnesia dist" 'cargo test -p dreamvm-acceptance --test mnesia_dist --no-fail-fast -- --ignored --show-output --test-threads=1'
    # Cross-node {alias, demonitor} differential vs a real C BEAM peer, both legs:
    # the outbound DOP_ALIAS_SEND leg AND the full 4-direction differential
    # (DREAM-as-alias-owner inbound + cross-node monitor DOWN both directions). The
    # monitor legs require DREAM to advertise DFLAG_DIST_MONITOR / _NAME in the
    # handshake; without them a real C peer downgrades cross-node monitors to
    # connection-supervision-only and never sends DOP_MONITOR_P / DOP_MONITOR_P_EXIT
    # (erts_dsig_send_monitor / erts_dsig_send_m_exit early-return). Now GREEN.
    sweep_step "cross-node alias send" 'cargo test -p dreamvm-acceptance --test cross_node_alias_demonitor_diff --no-fail-fast -- cross_node_alias_send_dream_to_cbeam_matches_otp --ignored --show-output --test-threads=1'
    sweep_step "cross-node alias demonitor" 'cargo test -p dreamvm-acceptance --test cross_node_alias_demonitor_diff --no-fail-fast -- cross_node_alias_demonitor_matches_cbeam --ignored --show-output --test-threads=1'
    # Cross-node exit/2 (DOP_EXIT2 / DOP_ALTACT_SIG_SEND) differential vs a real C BEAM
    # peer: NAMED + ALIASED exit targets, both directions. Exercises the exit-signal
    # From-pid identity round-trip plus exit(Alias, Reason) routing (OTP 24+ accepts a
    # process alias as an exit/2 target -> ALTACT_SIG exit). OTP 29.0.1 oracle:
    # {exit_named_probe, true, custom_named_reason} / {exit_alias_probe, true,
    # custom_alias_reason}. Now GREEN.
    sweep_step "cross-node exit named/alias" 'cargo test -p dreamvm-acceptance --test cross_node_exit_named_alias_diff --no-fail-fast -- cross_node_exit_named_alias_matches_cbeam --ignored --show-output --test-threads=1'
    sweep_step "global converge under churn" 'cargo test -p dreamvm-acceptance --test global_converge --no-fail-fast -- global_cluster_survives_dist_churn_and_converges_when_gap_closes --ignored --show-output --test-threads=1'
    sweep_report "acceptance-suite"

# Profile-guided-optimization release build (docs/perf/experiments/
# pgo-release-build.md). Two-phase: an instrumented build trains on the
# committed perf rigs + fixtures (the gate-basket shapes), then the final
# binary is rebuilt with the merged profile. Measured: ~11-22% over the plain
# release across pingpong/gs_pingpong/fib -- it more than erases the JIT
# carrying cost (the PGO'd JIT binary beats the plain INTERPRETER build on
# pure message-passing). Needs `rustup component add llvm-tools` (the
# version-matched llvm-profdata; the system one may be a different LLVM).
# ~10 min (two full release builds + training runs). The final binary is
# `target/release/dreamvm`.
release-pgo: _guard-cargo-target
    #!/usr/bin/env bash
    set -euo pipefail
    PROFDIR=$(mktemp -d /tmp/dream-pgo-XXXXXX)
    trap 'rm -rf "$PROFDIR"' EXIT
    SYSROOT=$(rustc --print sysroot)
    PROFDATA=$SYSROOT/lib/rustlib/x86_64-unknown-linux-gnu/bin/llvm-profdata
    [ -x "$PROFDATA" ] || { echo "error: llvm-profdata missing -- run: rustup component add llvm-tools" >&2; exit 1; }
    FIX=crates/dreamvm-test-fixtures/fixtures
    echo "== PGO 1/3: instrumented build =="
    RUSTFLAGS="-Cprofile-generate=$PROFDIR" cargo build --release -p dreamvm-cli
    echo "== PGO 2/3: training (the gate-basket shapes) =="
    B=target/release/dreamvm
    $B escript scripts/perf-rigs/pingpong.escript 200000 > /dev/null
    $B escript scripts/perf-rigs/gs_pingpong.escript call_default 100000 > /dev/null
    $B escript scripts/perf-rigs/parscale.escript 8 3 200000 > /dev/null
    $B escript scripts/perf-rigs/mscheduler_stress.escript > /dev/null
    $B run $FIX/fib.beam fib:fib/1 28 > /dev/null
    $B run $FIX/gc_stress.beam gc_stress:run/2 5000000 0 > /dev/null 2>&1
    "$PROFDATA" merge -o "$PROFDIR/merged.profdata" "$PROFDIR"/*.profraw
    echo "== PGO 3/3: optimized build =="
    RUSTFLAGS="-Cprofile-use=$PROFDIR/merged.profdata" cargo build --release -p dreamvm-cli
    echo "PGO release built: target/release/dreamvm"
