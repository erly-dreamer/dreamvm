# dreamvm-test-toolchain

Layer: exempt (test infrastructure; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-test-toolchain` gives workspace tests one way to find and inspect
installed OTP and Elixir toolchains, run bounded child processes, and share a
warm canonical C-BEAM oracle pool. It exists separately from `dreamvm-test` so
low-level crates such as `dreamvm` can use discovery and bounded execution
without creating a dependency cycle through the public test facade.

`OtpInstallation::discover` checks `DREAM_OTP_ROOT`, then asks the `erl` on
`PATH` for `code:root_dir()`. From the resulting root, tests can resolve an
executable, list application `ebin` directories, or find one named application.
Failures retain the configured root or failed PATH query and tell the
contributor how to provide the pinned toolchain.

`ElixirInstallation::discover` checks `DREAM_ELIXIR_ROOT`, then resolves the
real `elixir` executable on `PATH` and walks from `<root>/bin/elixir` to the
installation root. Tests can list the installation's application `ebin`
directories without starting the Elixir runtime or assuming a mise layout or
contributor home directory.

Discovery accepts only the `mise.toml`-pinned OTP release. `OtpInstallation::discover`
resolves `erl` on `PATH` to an absolute path, boots it once with the emulator
flags (`ERL_FLAGS`, `ERL_AFLAGS`, `ERL_ZFLAGS`) removed to learn both the root
and the engine flavor, and rejects a present-but-wrong release as an error
rather than a reason to skip. Successful discovery results are cached per
`(DREAM_*_ROOT, PATH)` environment snapshot, verified canonical `erl` paths are
cached for `require_canonical_beam`, and `ebin_dirs` results are cached per
`(root, lib_mtime)` so repeated lookups in the same test binary avoid redundant
subprocesses and directory scans while still honoring environment changes.

`run_bounded`, `output_bounded`, and `spawn_bounded` run a command the test
builds in its own process group, drain its output from the start, and wake via
a condvar as soon as the child's output pipes close on exit (with adaptive
sub-millisecond post-EOF backoff for the window between descriptor teardown and
process exit status). When the command exits or hits its wall-clock bound, the
whole group is killed so no VM a leg started outlives it. A process that leaves
the group, such as a daemon that calls `setsid`, survives that kill and can
hold the output pipes open; the drains get `DRAIN_GRACE` (2 seconds) more via
the same condvar, after which the run returns what it read and its `stderr`
ends with a line naming the pipe still open. Dropping a `BoundedChild` without
waiting kills its group and reaps it.

`OtpOraclePool` (and its lazy process-wide handle `OtpOraclePool::global`)
manages a bounded pool of persistent canonical C-BEAM workers (`require_canonical_beam`
verified, `ERL_*FLAGS` removed) spawned inside bounded process groups. Each
worker connects back over an ephemeral `127.0.0.1:0` loopback TCP socket with
`{packet, 4}` framing, keeping `standard_io` isolated so `io:format`,
`erlang:display`, or OTP `logger` output never corrupts frames. Every
`eval_erl`, `apply_etf`, and `compile_erl` request runs in a fresh monitored
process; `compile_erl` caches deterministic `.beam` outputs by
`SHA-256(PINNED_OTP_VERSION || source)`. If a request times out or hits a
transport error, the worker's `BoundedChild` is dropped immediately (killing
and reaping its process group) and replaced transparently on the next request.
Dropping a pool kills and reaps every idle worker group.

This is test infrastructure and is excluded from the production layer graph.
The consuming test decides whether an unavailable external tool is an optional
local prerequisite or a release failure.

Run its focused checks with:

```console
cargo test -p dreamvm-test-toolchain
RUSTDOCFLAGS="-D warnings" cargo doc -p dreamvm-test-toolchain --no-deps
```
