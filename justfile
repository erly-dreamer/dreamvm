# DREAM task runner
#
# Tiers. Each answers one question, and `just preflight` composes them.
#
# `just integrity` -- are the repo's cross-cutting invariants intact? Layer
#                     rules, version stamps, BIF duplicates,
#                     toolchain resolution, compat
#                     matrix, doc links and style, surface inventory, fixture
#                     provenance, trace oracle. Seconds for the whole set, and
#                     it runs first among the sweeps that need a build (in
#                     `gate` and `preflight` only the cheap agent-pool cache
#                     guard and release prerequisites precede it) -- it used
#                     to run last, which made a broken doc link a 36-minute
#                     discovery.
# `just corpus`    -- does DREAM behave the way the upstream project's own test
#                     suite says? Per-case verdicts against a committed
#                     baseline. `just corpus-regen SUITE` re-records one.
#
# `just gate`      -- integrated candidate check: the integrity tier plus
#                     formatting, clippy,
#                     generated-surface and cross-crate schema checks,
#                     agent-pool cache relocation, standalone Rust consumers,
#                     and native SDK lints.
# `just check`     -- gate + fast tests (lib + integration). Catches
#                     test regressions when a candidate warrants broader local
#                     coverage without running the full preflight.
# `just preflight` -- full local CI sweep. Covers fmt, build, clippy,
#                     strict pinned-tool, offline Hex fixture, and PTY
#                     prerequisites, nextest +
#                     doctests, launcher compatibility differential, and
#                     the full `just gate` integrity set (check-layers,
#                     check-bif-duplicates,
#                     check-compat-matrix, surface inventory, fixture and trace
#                     checks, external Rust consumers, and native SDK lints),
#                     with the ordinary C1 composition exercised in nextest.
#                     Run before final acceptance. Delegates to `cargo xtask
#                     preflight`.
# `just plt-check`: manual release/nightly dialyzer PLT harness.
# `just check-layers` -- layer rule only.
# `just fmt`       -- format the workspace.
# `just fmt-check` -- fmt-check only (subset of `just gate`).
# `just lint`      -- clippy `-D warnings` only (subset of `just gate`).
# `just acceptance-test <binary> [filter]` -- run one acceptance test binary
#                     against freshly built runtime and Phoenix artifacts.
# `just check-sdk-consumer` -- compile the standalone Rust consumer fixtures.
# `just rustler-oracle` checks the retained stock OTP/Rustler NIF oracle under
#                     `acceptance/rustler_oracle/`.
# `just liveview-parity` runs the browser-free `dreamvm-liveview` wire/host
#                     parity harness under `acceptance/liveview_parity/`.
# `just liveview-parity-browser` runs the Playwright/Chromium browser suite
#                     under `acceptance/liveview_parity/`.
# `just compat-cli` -- compare launcher help, version, status, and streams with
#                     the OTP and Elixir tools selected by mise.
# `just native-boundary-bench` -- release-profile codec and process-home
#                     measurements through the public Rust facade.

# Export recipe parameters (PKG, SEL, SUITE, JOBS, ONLY, test, filter) as
# environment variables so recipe lines can quote them (see `"$PKG"` below)
# instead of interpolating raw caller text into shell source.
set export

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
    sweep_step "corpus coverage" 'cargo xtask corpus-coverage --check'
    sweep_report "integrity"

# Every integrity invariant that is expected to PASS today. `gate` runs this
# core as a step and repeats the `corpus-coverage` check as its final sweep
# step; `integrity` adds that coverage check directly. `preflight` dispatches
# its own stages -- corpus status, corpus classification, the shared
# integrity-gate set, and the same final coverage check -- rather than
# calling this recipe.
integrity-core: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    sweep_step "layers"                'cargo xtask check-layers'
    sweep_step "profiles"              'cargo xtask check-profiles'
    sweep_step "version stamps"        'cargo xtask check-version-stamps'
    sweep_step "ecosystem anchors"     'cargo xtask check-ecosystem-anchors'
    sweep_step "corpus status"         'cargo xtask corpus-status --check'
    sweep_step "corpus classification" 'cargo xtask check-corpus-classification'
    sweep_step "BIF duplicates"        'cargo xtask check-bif-duplicates'
    sweep_step "test deadlines"        'cargo xtask check-test-deadlines'
    sweep_step "toolchain resolution"  'cargo xtask check-toolchain-resolution'
    sweep_step "compat matrix"         'cargo xtask check-compat-matrix'
    sweep_step "doc links"             'cargo xtask check-doc-links'
    sweep_step "doc style"             'cargo xtask check-doc-style'
    sweep_step "examples"              'cargo xtask check-examples'
    sweep_step "parity hygiene"        'cargo xtask check-parity-hygiene'
    sweep_step "determinism hygiene"   'cargo xtask check-determinism-hygiene'
    sweep_step "surface inventory"     'cargo xtask surface-inventory'
    sweep_step "fixture provenance"    'cargo xtask check-fixture-provenance'
    sweep_step "trace oracle"          'cargo xtask check-trace-oracle'
    sweep_step "companion beams"       'cargo xtask check-companion-beams'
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
    cargo xtask ecosystem run {{ if PKG != "" { "\"$PKG\"" } else { "" } }} {{ if SEL != "" { "\"$SEL\"" } else { "" } }}

# List the ecosystem packages; with PKG, list what a selector can name inside it.
ecosystem-list PKG="": _guard-cargo-target
    cargo xtask ecosystem list {{ if PKG != "" { "\"$PKG\"" } else { "" } }}

# Verify EVERY committed baseline, several at a time.
#
# The recurring operation: re-running the whole corpus is how a regression is
# caught, and one suite at a time wastes most of the machine. JOBS defaults to
# half the cores, capped -- headroom on purpose, because timetrap-marginal
# suites are decided by load rather than by cores.
corpus-all JOBS="" ONLY="": _guard-cargo-target
    cargo xtask corpus-run-all {{ if JOBS != "" { "--jobs \"$JOBS\"" } else { "" } }} {{ if ONLY != "" { "--only \"$ONLY\"" } else { "" } }}

# Record a baseline for every corpus suite that has none, several at a time.
corpus-harvest JOBS="" ONLY="": _guard-cargo-target
    cargo xtask corpus-regen-all {{ if JOBS != "" { "--jobs \"$JOBS\"" } else { "" } }} {{ if ONLY != "" { "--only \"$ONLY\"" } else { "" } }}

# Re-record EVERY baseline, not only the missing ones. For a change that moves
# the oracle rather than DREAM -- a harness repair, an OTP pin bump -- where
# `corpus-all` compares only DREAM's column and cannot see C BEAM's move.
corpus-rerecord JOBS="" ONLY="": _guard-cargo-target
    cargo xtask corpus-regen-all --rerecord {{ if JOBS != "" { "--jobs \"$JOBS\"" } else { "" } }} {{ if ONLY != "" { "--only \"$ONLY\"" } else { "" } }}

corpus SUITE="lists_SUITE": _guard-cargo-target
    cargo xtask corpus run {{ if SUITE != "" { "\"$SUITE\"" } else { "" } }}

corpus-regen SUITE="lists_SUITE": _guard-cargo-target
    cargo xtask corpus regen {{ if SUITE != "" { "\"$SUITE\"" } else { "" } }}

# Integrated candidate gate. Keep this list in sync with xtask preflight.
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
    sweep_step "script tests" 'bash scripts/test-scripts.sh'
    sweep_step "formatting" 'cargo fmt --check --all'
    sweep_step "clippy (workspace)" 'cargo clippy --workspace --all-targets -- -D warnings'
    sweep_step "clippy (rustler serde)" 'cargo clippy -p rustler --features serde --all-targets -- -D warnings'
    sweep_step "clippy (liveview parity)" 'cargo clippy --frozen --manifest-path acceptance/liveview_parity/Cargo.toml --all-targets -- -D warnings'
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
    sweep_step "rustler serde tests" 's=0; cargo nextest run -p rustler --features serde --no-fail-fast || s=$?; cargo test --doc -p rustler --features serde --no-fail-fast || s=$?; exit $s'
    sweep_step "SDK consumers" 'cargo xtask check-sdk-consumer'
    sweep_step "gleam-cache oracle" 'cargo xtask check-gleam-cache-oracle'
    sweep_step "native boundary bench smoke" 'cargo test --benches -p dreamvm --no-fail-fast'
    # The lint walks directories recursively, so naming `examples` covers each
    # example as it lands.
    sweep_step "native SDK lints" 'cargo run --quiet -p dreamvm-cli -- check --lint --deny-lints examples acceptance/liveview_parity/src acceptance/liveview_parity/tests crates/dreamvm-liveview/src crates/dreamvm-liveview/tests tests/external-consumers/native-sdk/src'
    # Last because that is the honest reading order, so a red corpus verdict
    # arrives alongside whatever else broke instead of masking it.
    sweep_step "corpus coverage" 'cargo xtask corpus-coverage --check'
    sweep_report "gate"

# Candidate gate + fast tests. Adds `cargo test --lib --tests` to `just gate`
# when a BIF / registry / IR change warrants broader local coverage. Doctests
# and the full workspace nextest suite (which covers the JIT) are left to
# `just preflight`.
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
    # Direct BEAM drivers share the production interpreter thread stack.
    sweep_step "tests (lib + integration)" 'RUST_MIN_STACK=16777216 cargo test --workspace --lib --tests --no-fail-fast --quiet'
    sweep_report "check"

# Full local CI sweep. Missing lock-pinned Mix dependencies are prepared before
# required release dependencies are checked; unavailable pinned tools or Unix
# PTY support fail rather than silently reducing coverage.
preflight: _guard-cargo-target
    cargo xtask preflight

# Manual release/nightly dialyzer PLT harness. Builds an erts classic PLT on
# DREAM, verifies OTP can read it, and compares DREAM-vs-OTP analysis output
# using that DREAM-built PLT. This takes several minutes and is intentionally
# ignored by the default nextest/preflight suite. Note: the test reports
# success without exercising the oracle when no pinned OTP installation is
# resolved, so a green run alone does not prove the comparison ran.
plt-check: _guard-cargo-target
    cargo nextest run -p dreamvm-cli --test dream_dialyzer_diff dream_built_plt_matches_otp_analysis --run-ignored only --test-threads=1

# Layer rule only.
check-layers: _guard-cargo-target
    cargo xtask check-layers

# Corpus classification only. `gate` runs it through `integrity-core` and
# `preflight` dispatches it directly; this recipe runs it alone when you want
# its verdict by itself.
check-corpus-classification: _guard-cargo-target
    cargo xtask check-corpus-classification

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

# Run the retained stock OTP/Rustler NIF oracle (slow; preflight only).
rustler-oracle: _guard-cargo-target
    cargo xtask check-rustler-oracle

# Compile the relocated `dreamvm-liveview` wire and browser parity harness.
liveview-parity-check: _guard-cargo-target
    cargo test --manifest-path acceptance/liveview_parity/Cargo.toml --all-targets --no-run

[private]
_liveview-parity-beam version="1.1.30": _guard-cargo-target
    #!/usr/bin/env bash
    set -euo pipefail
    target_dir="$(bash scripts/cargo-target-dir.sh)"
    fixture=acceptance/liveview_parity/beam
    if [ "{{version}}" = "1.2.14" ]; then
        cache="$target_dir/liveview-parity-beam-1.2"
        beam_root="$cache/test"
        mkdir -p "$cache"
        # Reuse the release fixture's locked LiveView package with the parity app's other deps.
        awk '/^  "phoenix_live_view":/ {
            if (FNR == NR) { liveview = $0; next }
            if (liveview !~ /"1[.]2[.]14"/) exit 1
            print liveview; next
        } FNR != NR' acceptance/phoenix_app/mix.lock "$fixture/mix.lock" > "$cache/mix.lock"
        export DREAMVM_LIVEVIEW_PARITY_LOCK="$cache/mix.lock"
        lock="$cache/mix.lock"
    else
        cache="$target_dir/liveview-parity-beam"
        beam_root="${DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT:-$cache/test}"
        lock="$fixture/mix.lock"
    fi
    deps_path="$cache/deps"
    mkdir -p "$beam_root" "$deps_path"
    lock_sha="$(sha256sum "$lock" | awk '{print $1}')"
    stamp_file="$deps_path/.mix-lock.sha256"
    if [ ! -d "$deps_path/phoenix_live_view" ] || [ ! -f "$stamp_file" ] || [ "$(cat "$stamp_file")" != "$lock_sha" ]; then
        (cd "$fixture" && (MIX_ENV=test MIX_BUILD_PATH="$beam_root" MIX_DEPS_PATH="$deps_path" HEX_OFFLINE=1 mise exec -- mix deps.get >/dev/null || MIX_ENV=test MIX_BUILD_PATH="$beam_root" MIX_DEPS_PATH="$deps_path" mise exec -- mix deps.get))
        printf '%s\n' "$lock_sha" > "$stamp_file"
    fi
    rm -f "$fixture/.mix/compile.lock"
    (cd "$fixture" && MIX_ENV=test MIX_BUILD_PATH="$beam_root" MIX_DEPS_PATH="$deps_path" mise exec -- mix compile)
    rm -f "$fixture/.mix/compile.lock"

# Prepare the locked Phoenix test beam tree and run the browser-free
# `dreamvm-liveview` wire and host-contract parity suite.
liveview-parity *ARGS: _liveview-parity-beam
    #!/usr/bin/env bash
    set -euo pipefail
    target_dir="$(bash scripts/cargo-target-dir.sh)"
    beam_root="${DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT:-$target_dir/liveview-parity-beam/test}"
    DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT="$beam_root" RUST_MIN_STACK=16777216 CARGO_PROFILE_TEST_OPT_LEVEL=1 cargo test --manifest-path acceptance/liveview_parity/Cargo.toml --test liveview_wire {{ ARGS }} -- --test-threads=1

# Run the real Chromium / Playwright LiveSocket browser parity suite under
# `acceptance/liveview_parity/`.
liveview-parity-browser *ARGS: _guard-cargo-target
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${DREAMVM_PLAYWRIGHT_MODULE:-}" ] || [ -z "${DREAMVM_CHROMIUM:-}" ]; then
        echo "error: liveview-parity-browser requires both DREAMVM_PLAYWRIGHT_MODULE (path to an installed 'playwright' Node module) and DREAMVM_CHROMIUM (path to a Chromium executable)" >&2
        exit 1
    fi
    just _liveview-parity-beam
    target_dir="$(bash scripts/cargo-target-dir.sh)"
    beam_root="${DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT:-$target_dir/liveview-parity-beam/test}"
    DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT="$beam_root" RUST_MIN_STACK=16777216 CARGO_PROFILE_TEST_OPT_LEVEL=1 cargo test --manifest-path acceptance/liveview_parity/Cargo.toml --test liveview_browser {{ ARGS }} -- --test-threads=1

# Run the adapter against both locked Phoenix LiveView versions.
liveview-flash-parity: (_liveview-effect-parity "flash")

liveview-stream-parity: (_liveview-effect-parity "stream")

[private]
_liveview-effect-parity suite: _liveview-parity-beam (_liveview-parity-beam "1.2.14")
    #!/usr/bin/env bash
    set -euo pipefail
    target_dir="$(bash scripts/cargo-target-dir.sh)"
    run_parity() {
        local root="$1" version="$2"
        local paths=()
        if [ ! -d "$root/lib/phoenix_live_view/ebin" ]; then
            echo "Missing Phoenix LiveView $version test BEAM tree at $root" >&2
            exit 1
        fi
        for dir in "$root"/lib/*/ebin; do
            if [ -d "$dir" ]; then paths+=(-pa "$dir"); fi
        done
        ERL_CRASH_DUMP=/dev/null mise exec -- elixir "${paths[@]}" -e '
          [expected, script] = System.argv()
          :ok = Application.load(:phoenix_live_view)
          actual = to_string(Application.spec(:phoenix_live_view, :vsn))
          if actual != expected, do: raise("expected Phoenix LiveView #{expected}, loaded #{actual}")
          IO.puts("Phoenix LiveView #{actual}")
          Code.require_file(script)
        ' -- "$version" "acceptance/liveview_parity/beam/test_support/{{suite}}_parity.exs"
    }
    run_parity "${DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT:-$target_dir/liveview-parity-beam/test}" "1.1.30"
    run_parity "$target_dir/liveview-parity-beam-1.2/test" "1.2.14"

# Strict launcher differentials. Unlike the embedded-runtime tests, these need
# the pinned OTP, Elixir, and Gleam development tools installed through mise.
# The controlling-PTY IEx test runs here instead of parallel nextest because it
# boots both the reference VM and DREAM and is sensitive to host contention.
compat-cli: _guard-cargo-target
    #!/usr/bin/env bash
    set -uo pipefail
    source scripts/sweep.sh
    sweep_step "launcher compatibility" 'cargo test -p dreamvm-cli --test dream_run_erl_pipe_to --test dream_compat_pinned_launchers compatibility_ --no-fail-fast -- --ignored --nocapture --test-threads=4'
    sweep_step "interactive IEx Ctrl+C" 'cargo test -p dreamvm-cli --test dream_iex_ctrlc_break_diff iex_ctrlc_raises_break_menu_and_a_halts --no-fail-fast -- --ignored --exact --nocapture --test-threads=1'
    sweep_report "compat-cli"

# Measure the maintained Rust/BEAM boundary matrix. Criterion builds with the
# optimized bench profile. VM boot and service spawn are outside timed regions;
# see docs/reference/rust-sdk/performance.md for the complete comparison boundary.
native-boundary-bench: _guard-cargo-target
    cargo bench -p dreamvm --bench native_boundary

# Run the full test suite.
#
# `--no-fail-fast` for the same reason it is the nextest default here: without
# it the first failing test binary cancels the several hundred behind it, and
# what comes back is one failure rather than the state of the tree.
test: _guard-cargo-target
    # Direct BEAM drivers share the production interpreter thread stack.
    RUST_MIN_STACK=16777216 cargo test --workspace --no-fail-fast

# DREAM-vs-C-BEAM wall-clock perf oracle (manual; NOT in preflight/CI).
#
# Runs identical Erlang workloads (ring, sieve, factorial) through DREAM's
# non-interactive `dreamvm run` path and the mise-pinned `erl`, subtracts
# each VM's start-up floor, and prints the startup-subtracted compute ratio.
# Builds the release
# `dreamvm-cli` first. Like the criterion benches, this is a measurement tool,
# not a gate -- it spawns an external OTP toolchain and takes tens of seconds.
# Env knobs: REPS (median over N, default 7), WARMUP, BAR, DREAMVM_BIN, FIXTURES.
# See scripts/perf-throughput.sh header.
perf-throughput: _guard-cargo-target
    bash scripts/perf-throughput.sh

# Measure idle-process memory density with the same committed BEAM on DREAM
# and the mise-pinned, single-scheduler OTP runtime. The harness alternates
# runtime order, uses each subject's initial zero-worker state as its same-PID
# baseline, gates bounded increments against current host and every visible
# cgroup ancestor, and emits one versioned JSON packet. This is maintainer
# evidence, not a gate.
# See scripts/perf-process-density.py header for sampling and safety boundaries.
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
    rm -f acceptance/phoenix_app/.mix/compile.lock
    cd acceptance/phoenix_app && MIX_ENV=prod mise exec -- mix deps.compile --force
    cd acceptance/phoenix_app && MIX_ENV=prod mise exec -- mix compile --force
    rm -f acceptance/phoenix_app/.mix/compile.lock
    test -f acceptance/phoenix_app/_build/prod/lib/dream_acceptance/ebin/dream_acceptance.app
    @echo "Built acceptance app ebin under acceptance/phoenix_app/_build/"

# Build and install DREAM into ~/.local/share/dream/<vsn>/ (OTP-compatible FHS
# layout with bin/dreamvm, DREAM compatibility links, an external-EPMD shim,
# and erts-<vsn>/bin/ symlinks).
# Builds the release binary first, then installs it; `cargo xtask install`
# errors if the binary is missing rather than searching for one.
#
# After install, add ~/.local/share/dream/<vsn>/bin to PATH to use `erl` as
# the DREAM binary.  Mix release boot scripts resolve $ROOTDIR from the
# installed tree. See `docs/guides/install.md` "OTP-style release tree".
install: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    cargo xtask install

# Remove stale agent worktrees under .claude/worktrees whose commits are all
# reachable from main, with their branches and configured Cargo targets.
# Locked worktrees and worktrees with uncommitted or untracked content are kept.
# Prints a per-worktree status line and a final "Pruned N / freed ~K MB" summary.
# Always run `just prune-worktrees-dry` first to confirm the hit set.
prune-worktrees: _guard-cargo-target
    cargo xtask prune-worktrees

# Dry-run version: shows what would be pruned without deleting anything.
prune-worktrees-dry: _guard-cargo-target
    cargo xtask prune-worktrees --dry-run

# Prepare the release binaries and BEAM application used by the whole-system
# acceptance tests. The suite uses private EPMD instances and ephemeral ports,
# but remains separate from `just preflight` because it starts real services
# and takes substantially longer than the normal edit loop.
_acceptance-runtime: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    target_dir="$(bash scripts/cargo-target-dir.sh)"; "$target_dir/release/dreamvm" build --manifest acceptance/phoenix.dreamvm.toml --locked --eject "$target_dir/acceptance-phoenix" --output "$target_dir/release/dreamvm-phoenix"

# Prepare the source-backed Phoenix development runtime. Unlike the release
# acceptance path above, this executable deliberately omits the Phoenix bundle
# and loads the freshly compiled Mix tree from `[code].paths`.
_acceptance-dev-runtime: _guard-cargo-target
    cargo build --release -p dreamvm-cli
    target_dir="$(bash scripts/cargo-target-dir.sh)"; "$target_dir/release/dreamvm" build --manifest acceptance/phoenix-dev.dreamvm.toml --locked --eject "$target_dir/acceptance-phoenix-dev" --output "$target_dir/release/dreamvm-phoenix-dev"
    # Recompile the acceptance app's prod ebin so the harness never boots a
    # stale `.beam` (deps are the one-time `acceptance-fixtures` prereq; this
    # `mix compile` is fast when up-to-date and needs no network). Without it,
    # editing `phoenix_app/lib` without re-running `acceptance-fixtures` leaves
    # the harness serving an old beam -- e.g. a new `handle_event` clause is
    # absent, so the LV crashes FunctionClauseError and the test times out.
    rm -f acceptance/phoenix_app/.mix/compile.lock
    cd acceptance/phoenix_app && MIX_ENV=prod mise exec -- mix compile
    rm -f acceptance/phoenix_app/.mix/compile.lock
    test -f acceptance/phoenix_app/_build/prod/lib/dream_acceptance/ebin/dream_acceptance.app

# Run one acceptance test binary without risking stale release or Phoenix
# artifacts. `filter` is optional; an empty filter runs the whole test binary.
# Example:
#   just acceptance-test phoenix_features
acceptance-test test filter="": _acceptance-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAMVM_ACCEPTANCE_STRICT=1 DREAMVM_ACCEPTANCE_APP_SOURCE=bundle DREAMVM_BIN="$target_dir/release/dreamvm-phoenix" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test "$test" {{ if filter != "" { "\"$filter\"" } else { "" } }} -- --test-threads=1 --nocapture

# Run one Phoenix test against loose Mix output for a shorter Elixir source
# edit loop. Release acceptance uses `acceptance-test` and the embedded bundle.
acceptance-test-dev test filter="": _acceptance-dev-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAMVM_ACCEPTANCE_STRICT=1 DREAMVM_ACCEPTANCE_APP_SOURCE=filesystem DREAMVM_BIN="$target_dir/release/dreamvm-phoenix-dev" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test "$test" {{ if filter != "" { "\"$filter\"" } else { "" } }} -- --test-threads=1 --nocapture

acceptance: _acceptance-runtime _acceptance-dev-runtime
    DREAMVM_ACCEPTANCE_STRICT=1 bash scripts/strict-test.sh just _acceptance-suite

# Prove that Phoenix.CodeReloader recompiles changed Elixir through the
# assembled application's Mix command before serving the next request.
acceptance-phoenix-reload: _acceptance-dev-runtime
    target_dir="$(bash scripts/cargo-target-dir.sh)"; DREAMVM_ACCEPTANCE_STRICT=1 DREAMVM_BIN="$target_dir/release/dreamvm-phoenix-dev" RUSTFLAGS="--cfg acceptance" bash scripts/strict-test.sh cargo test -p dreamvm-acceptance --test phoenix_code_reload -- --test-threads=1 --nocapture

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
    export DREAMVM_BUILD_SCRATCH_DIR="$target_dir/dreamvm-build-scratch"
    sweep_step "phoenix code reload" 'DREAMVM_BIN="$target_dir/release/dreamvm-phoenix-dev" RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test phoenix_code_reload --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "cluster" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test cluster --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "multi-peer remote monitor" 'cargo test -p dreamvm-acceptance --test multi_peer_remote_monitor --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "channels" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test channels --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "liveview wire" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test liveview_wire --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "liveview deep wire" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test liveview_deep_wire --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "liveview parity" 'just liveview-parity'
    sweep_step "liveview flash parity" 'just liveview-flash-parity'
    sweep_step "liveview stream parity" 'just liveview-stream-parity'
    sweep_step "phoenix features" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test phoenix_features --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "http2" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test http2 --no-fail-fast -- --show-output --test-threads=1'
    sweep_step "live dashboard OS data" 'RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance --test live_dashboard_os_data --no-fail-fast -- --show-output --test-threads=1'
    # Daemon-spawn / OTP-oracle tests are ignored in the default Cargo run to
    # avoid parallel-load flakes. Run them serially and expose their output so
    # the strict wrapper can reject an internal skip.
    sweep_step "build application bundle" 'cargo test -p dreamvm-cli --test dream_build_application_bundle --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build child tools" 'cargo test -p dreamvm-cli --test dream_build_child_tools --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build mix producer" 'cargo test -p dreamvm-cli --test dream_build_mix_producer --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build beam projects" 'cargo test -p dreamvm-cli --test dream_build_beam_projects --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "build runtime profiles" 'cargo test -p dreamvm-cli --test dream_build_runtime_profiles --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "daemon --start Phoenix boot" 'cargo test -p dreamvm-cli --test dream_daemon_lifecycle --no-fail-fast -- daemon_start_flag_boots_acceptance_app_and_exits_cleanly --ignored --show-output --test-threads=1'
    sweep_step "erl smoke" 'cargo test -p dreamvm-cli --test dream_erl_smoke --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "application crash node-down differential" 'cargo test -p dreamvm-cli --test dream_application_crash_node_down_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "dets advanced differential" 'cargo test -p dreamvm-cli --test dream_dets_advanced_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "dets dirty recovery differential" 'cargo test -p dreamvm-cli --test dream_dets_integrity_diff --no-fail-fast -- dream_dets_dirty_recovery_matches_otp --ignored --show-output --test-threads=1'
    sweep_step "dist BIF differential" 'cargo test -p dreamvm-cli --test dream_dist_bif_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "erl eval differential" 'cargo test -p dreamvm-cli --test dream_erl_eval_diff --no-fail-fast -- dream_erl_eval_values_match_otp --ignored --show-output --test-threads=1'
    sweep_step "profiler trace differential" 'cargo test -p dreamvm-cli --test dream_profiler_trace_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "logger surface differential" 'cargo test -p dreamvm-cli --test dream_logger_surface_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "logger internals differential" 'cargo test -p dreamvm-cli --test dream_logger_internals_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "remote group-leader input differential" 'cargo test -p dreamvm-acceptance --test remote_group_leader_input_sync_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "remote group-leader output differential" 'cargo test -p dreamvm-acceptance --test remote_group_leader_io_sync_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "mnesia dist" 'cargo test -p dreamvm-acceptance --test mnesia_dist --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "signal order differential" 'cargo test -p dreamvm-acceptance --test dist_signal_order_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    # Cross-node {alias, demonitor} differential vs a real C BEAM peer, both legs:
    # the outbound DOP_ALIAS_SEND leg AND the full 4-direction differential
    # (DREAM-as-alias-owner inbound + cross-node monitor DOWN both directions). The
    # monitor legs require DREAM to advertise DFLAG_DIST_MONITOR / _NAME in the
    # handshake; without them a real C peer downgrades cross-node monitors to
    # connection-supervision-only and never sends DOP_MONITOR_P / DOP_MONITOR_P_EXIT
    # (erts_dsig_send_monitor / erts_dsig_send_m_exit early-return).
    sweep_step "cross-node alias send" 'cargo test -p dreamvm-acceptance --test cross_node_alias_demonitor_diff --no-fail-fast -- cross_node_alias_send_dream_to_cbeam_matches_otp --ignored --show-output --test-threads=1'
    sweep_step "cross-node alias demonitor" 'cargo test -p dreamvm-acceptance --test cross_node_alias_demonitor_diff --no-fail-fast -- cross_node_alias_demonitor_matches_cbeam --ignored --show-output --test-threads=1'
    # Cross-node exit/2 (DOP_EXIT2 / DOP_ALTACT_SIG_SEND) differential vs a real C BEAM
    # peer: NAMED + ALIASED exit targets, both directions. Exercises the exit-signal
    # From-pid identity round-trip plus exit(Alias, Reason) routing (OTP 24+ accepts a
    # process alias as an exit/2 target -> ALTACT_SIG exit). Pinned-OTP oracle:
    # {exit_named_probe, true, custom_named_reason} / {exit_alias_probe, true,
    # custom_alias_reason}.
    sweep_step "cross-node exit named/alias/priority kill" 'cargo test -p dreamvm-acceptance --test cross_node_exit_named_alias_diff --no-fail-fast -- --ignored --show-output --test-threads=1'
    sweep_step "global converge under churn" 'cargo test -p dreamvm-acceptance --test global_converge --no-fail-fast -- global_cluster_survives_dist_churn_and_converges_when_gap_closes --ignored --show-output --test-threads=1'
    sweep_report "acceptance-suite"

# Profile-guided-optimization release build. Two-phase: an instrumented build
# trains on the committed perf rigs + fixtures (the gate-basket shapes), then
# the final binary is rebuilt with the merged profile. Measured: ~11-22% over
# the plain release across pingpong/gs_pingpong/fib -- it more than erases the
# JIT carrying cost (the PGO'd JIT binary beats the plain INTERPRETER build on
# pure message-passing). Needs `rustup component add llvm-tools` (the
# version-matched llvm-profdata; the system one may be a different LLVM).
# ~10 min (two full release builds + training runs). The final binary is
# `<cargo target-dir>/release/dreamvm`, resolved through the same lookup as
# the other recipes so relocated per-worktree targets work.
release-pgo: _guard-cargo-target
    #!/usr/bin/env bash
    set -euo pipefail
    PROFDIR=$(mktemp -d "${TMPDIR:-/tmp}/dream-pgo-XXXXXX")
    trap 'rm -rf "$PROFDIR"' EXIT
    SYSROOT=$(rustc --print sysroot)
    HOST=$(rustc -vV | sed -n 's/^host: //p')
    PROFDATA=$SYSROOT/lib/rustlib/$HOST/bin/llvm-profdata
    [ -x "$PROFDATA" ] || { echo "error: llvm-profdata missing for host $HOST -- run: rustup component add llvm-tools" >&2; exit 1; }
    FIX=crates/dreamvm-test-support/fixtures
    TARGET_DIR="$(bash scripts/cargo-target-dir.sh)"
    echo "== PGO 1/3: instrumented build =="
    # Encoded flags survive scratch paths containing spaces (RUSTFLAGS would
    # split on that whitespace).
    CARGO_ENCODED_RUSTFLAGS="-Cprofile-generate=$PROFDIR" cargo build --release -p dreamvm-cli
    echo "== PGO 2/3: training (the gate-basket shapes) =="
    B="$TARGET_DIR/release/dreamvm"
    "$B" escript scripts/perf-rigs/pingpong.escript 200000 > /dev/null
    "$B" escript scripts/perf-rigs/gs_pingpong.escript call_default 100000 > /dev/null
    "$B" escript scripts/perf-rigs/parscale.escript 8 3 200000 > /dev/null
    "$B" escript scripts/perf-rigs/mscheduler_stress.escript > /dev/null
    "$B" run "$FIX/fib.beam" fib:fib/1 28 > /dev/null
    "$B" run "$FIX/gc_stress.beam" gc_stress:run/2 5000000 0 > /dev/null 2>&1
    "$PROFDATA" merge -o "$PROFDIR/merged.profdata" "$PROFDIR"/*.profraw
    echo "== PGO 3/3: optimized build =="
    CARGO_ENCODED_RUSTFLAGS="-Cprofile-use=$PROFDIR/merged.profdata" cargo build --release -p dreamvm-cli
    echo "PGO release built: $TARGET_DIR/release/dreamvm"
