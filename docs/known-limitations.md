# Known limitations

This page lists current user-visible limits, not completed work or old milestone
history. Compatibility statements use the OTP version pinned in `mise.toml`.

DREAM is pre-1.0. APIs and packaging may change before the stability gate in
[ADR 0007](decisions/0007-versioning-and-stability.md).

## Availability

- DREAM is built from source. Crates are not published to crates.io and there
  are no supported prebuilt archives.
- The source workspace expects erly at `../erly/` and uses `mise.toml` for the
  tested Rust, Erlang, Elixir, and Gleam toolchains.

See [Installing DREAM](install.md) for the current supported path.

`dreamvm doctor` runs from a copied or assembled executable without the source
checkout or external BEAM tools. Its optional `--mise-toml FILE` check is for
contributors validating a source-development toolchain.

## BEAM compatibility gaps

### Sub-byte literal matching

The interpreter does not yet execute `i_bs_match_string` for a literal whose
length is not byte-aligned. Other sub-byte construction and matching paths are
implemented. A function clause containing that literal pattern can raise
`UnsupportedInstruction`.

Where practical, match the value as an integer segment instead of a literal
bitstring prefix.

### Native coverage counters

DREAM loads and executes coverage-related line opcodes, but it does not collect
OTP's native per-line coverage counters. The standard `cover` module can use
its form-patching fallback, so application coverage tools may still work. Code
that directly depends on the native `code:get_coverage` path does not receive
native counter data.

### Deep debugger inspection

Debugger attachment, breakpoints, suspension, and resume are available. Deep
inspection of a suspended process's saved registers and stack-frame slots is
not. DREAM does not currently retain the x-register snapshot and executable
line table needed by those debugger operations.

### Allocator detail from `system_info(info)`

`erlang:system_info(info)` returns `badarg`. OTP's result depends on ERTS
allocator carrier and block accounting. DREAM uses Rust allocation machinery
and does not fabricate an incomplete equivalent. The `loaded` and `dist` text
reports are implemented.

### Default regular-expression backend

The default `re` implementation uses the pure-Rust `fancy-regex` backend and
supports common lookaround, backreference, named-group, and conditional forms.
A small PCRE2-specific tail still differs or is rejected. The
`dreamvm-bif-erlang` component has an optional `c-pcre2` backend, but the
top-level CLI does not yet expose a supported feature switch for it.

### Non-Unix spawned-port options

On Unix, spawned ports support explicit `arg0`, descriptor 3/4 communication
through `nouse_stdio`, and fd-level `stderr_to_stdout` merging. Those options
are not yet portable to DREAM's other targets. In particular, Elixir
`System.cmd/3` calls using `arg0:` or `use_stdio: false` require Unix for now.

### Explicit Mix partition executable

DREAM puts an `elixir` compatibility link first on the VM's `PATH`, so Mix's
parallel dependency compiler finds the right child executable without extra
configuration. If an application explicitly sets
`MIX_OS_DEPS_COMPILE_PARTITION_ELIXIR_EXECUTABLE`, it must point to that
`elixir` link, not directly to the `dreamvm` multi-call binary. Tool selection
uses the invoked basename.

## Native extension compatibility

DREAM does not implement the general C NIF ABI used by `erlang:load_nif/2`.
This is a deliberate v0.x boundary, not a queued drop-in compatibility layer;
see [ADR 0025](decisions/0025-rust-native-nif-boundary.md).

Common native packages require a DREAM-native implementation or curated Rust/C
backend. Crypto, password hashing, JSON, regex, zlib, and zstd have first-party
surfaces, but that does not imply arbitrary third-party NIF binaries can load.

## Rust interoperability

The Rust SDK is active pre-1.0 work. Important current limits include:

- the default `dreamvm-native` feature set links the BEAM engine. Rust-only
  applications may disable default features and enable `native-processes` to
  omit bytecode execution, BIF implementations, ETS, ports, distribution, and
  code loading. The BEAM scheduler and native process kernel still have some
  duplicated lifecycle-driving code; see the
  [native-process compile boundary](design/native-process-capability-boundary.md);
- embedded configuration is local-only; it does not yet configure distribution
  or EPMD;
- multiple embedded VMs share one OS process, allocator, native code, and
  process-wide host facilities. They provide independent VM state and lifecycle,
  not hostile-tenant or crash isolation;
- adding code paths makes modules available but does not boot the OTP
  application controller or start applications;
- graceful shutdown covers registered application masters and the kernel
  shutdown hook, but detached and unsupervised processes remain the host
  application's responsibility;
- Fiber sends and calls support remote pids and `{Name, Node}`, including
  distribution monitor cleanup on replies, cancellation, and node loss.
  `global` and `via` still need a callback into BEAM to run their resolver
  contracts.

The maintainer-level [Rust interop issue register](rust-interop/known-issues.md)
contains the detailed evidence. The public surface remains subject to redesign
before 1.0.

## Upgrades and acceptance

Same-ERTS release handling and code change paths are implemented. Replacing the
emulator across ERTS versions is not supported. The complete three-node
Tokenboard rolling native-code upgrade is also not yet one strict,
uninterrupted release test; see [Rust interop acceptance](rust-interop/09-acceptance.md).

`just preflight` fails before the suite when the pinned toolchains,
`cargo-nextest`, or Unix PTY support are unavailable. A few network acceptance
tests can still print `SKIP` when the host cannot provide loopback or EPMD
behavior; inspect the output rather than treating a skipped scenario as release
evidence.

## Performance

Compatibility and performance are separate questions. Current measurements,
known bottlenecks, and benchmark commands live under [docs/perf](perf/README.md).
Do not use an old milestone ratio or a microbenchmark as a general workload
claim.

## Not currently supported

- General C NIF ABI compatibility.
- Hostile-tenant isolation inside one process. Separate-process sandboxing and
  restricted cluster gateways are design work, not current runtime features.
- wxErlang and GUI runtime integration.

WASM guests, serverless snapshots, and similar ideas are not supported
features. Their presence in design notes is not a delivery commitment.

## Reporting a discrepancy

If DREAM and the pinned OTP release behave differently on the same input, keep
the smallest reproducer and compare both engines. A compatibility issue should
land with a differential test whenever possible. Start with the
[compatibility matrix](beam-compat-matrix.md) and the
[test discipline](stewardship/test-discipline.md).
