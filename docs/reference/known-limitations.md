# Known limitations

DREAM is pre-1.0. This page lists the current user-visible gaps and
incompatibilities. For what DREAM can do today, including BEAM-only Phoenix
LiveView, distributed clusters, and Rust-driven BEAM applications, see
[What works end-to-end](what-works.md).

Compatibility statements below use the OTP version pinned in `mise.toml`
(currently OTP 29.0.5). APIs and packaging may change before the stability
gate; see [versioning and stability](../decisions/0007-versioning-and-stability.md).

## The five most likely to affect you

The rest of this page is exhaustive and ordered by subsystem. These five stop
the most people, so check them against your plans first.

1. **You build DREAM from source.** Nothing is published to crates.io and there
   are no prebuilt archives, so you need the source workspace and a sibling
   `erly` checkout. See [Availability](#availability).
2. **Existing C NIF binaries will not load.** DREAM implements no general C NIF
   ABI, so a dependency that ships a compiled `.so` needs a DREAM-native
   implementation or a curated Rust backend. Crypto, password hashing, JSON,
   regex, zlib, and zstd already have first-party surfaces. See
   [Native extension compatibility](#native-extension-compatibility).
3. **BEAM-started Rust entries are not registered under selected C1.** The
   `#[bif]` and Rustler shim codecs have focused tests, but generated native
   execution and BEAM-started Rust services await a selected resident binding.
   See [Native extension compatibility](#native-extension-compatibility).
4. **`native-processes` builds drop most of the BEAM surface.** Turning off the
   default features to get a Rust-only runtime also removes ETS, ports,
   distribution, code loading, and bytecode execution. Budget for that before
   choosing it. See [Rust interoperability](#rust-interoperability).
5. **The Rust API will change before 1.0.** Pin a commit for anything you
   depend on, and expect to update. See
   [Upgrades and acceptance](#upgrades-and-acceptance).

## Availability

- DREAM is built from source. Crates are not published to crates.io and there
  are no supported prebuilt archives.
- The source workspace expects [erly](https://github.com/dreamvm/erly) at `../erly/` and uses `mise.toml` for the
  tested Rust, Erlang, Elixir, and Gleam toolchains.

See [Installing DREAM](../guides/install.md) for the current supported path.

`dreamvm doctor` runs from a copied or assembled executable without the source
checkout or external BEAM tools. Its optional `--mise-toml FILE` check is for
contributors validating a source-development toolchain.

## BEAM compatibility gaps

### Native coverage counters

DREAM loads and executes coverage-related line opcodes, but it does not collect
OTP's native per-line coverage counters. The standard `cover` module can use
its form-patching fallback, so application coverage tools may still work. Code
that directly depends on the native `code:get_coverage` path does not receive
native counter data.

### Deep debugger inspection

Debugger attachment, breakpoints, suspension, resume, breakpoint enumeration
(`breakpoints/1,3`), and `breakpoint/3`'s line-level verdicts are available:
DREAM retains the executable-line markers a debug-info build emits.

What is not available is deep inspection of a suspended process's saved
registers and stack-frame slots — `stack_frames/2`, `peek_stack_frame_slot/4`,
`xregs_count/1`, and `peek_xreg/3`. Those need a register snapshot taken at the
suspend point and a frame view over DREAM's separate call and Y stacks, and they
raise `undef` rather than answering with an approximation.

### Default regular-expression backend

The default `re` implementation uses the pure-Rust `fancy-regex` backend and
supports common lookaround, backreference, named-group, and conditional forms.
A small PCRE2-specific tail (`\X` graphemes, `(?R)` recursion, `(?(DEFINE))`,
duplicate names, and the CR / `\R` newline modes) is rejected with an explicit
error rather than answered wrongly.

Build with `--features c-pcre2` to enable the PCRE2 backend and close that
tail; `--features c-openssl` does the same for the exotic crypto tail, and
`--features c-backends` turns on both. All three are off by default, so the
ordinary build stays pure-Rust and single-binary. `c-openssl` needs OpenSSL 3.x
and a C toolchain; `c-pcre2` compiles bundled PCRE2 source and needs a C
compiler. `dreamvm doctor` reports which backends the running executable has.

Enabling them does **not** make DREAM OTP-parity-complete — SLH-DSA, wx, and the
other deferred rows in [OTP parity gaps](otp-parity-gaps.md) stay open. See
[ADR 0047](../decisions/0047-cli-c-backend-forwarding.md).

### TLS features outside the rustls connection model

DREAM's `ssl` backend supports the Phoenix HTTPS path, TLS 1.2 and 1.3,
certificate verification, client and server certificates, SNI, ALPN, active
delivery, automatic session reuse, and server-side paused ClientHello
handshakes. The paused extension map includes the SNI and ALPN fields exposed
by rustls; DREAM cannot pause the client connector at its own ClientHello. It
does not support DTLS, TLS 1.2 renegotiation, manual ticket export/replay, or
0-RTT early data. Post-handshake key updates and exporters are available, with
two backend edges: rustls makes `ssl:update_keys(Socket, write)` request a peer
update too, and DREAM declines legacy non-canonical `ssl:prf/5` inputs.

`ssl:connection_information/1,2` does not report `session_id`. OTP answers a
32-byte value there: its default `middlebox_comp_mode` keeps the legacy
session id even on TLS 1.3. DREAM would report the same value if it could, but
rustls exposes no public accessor for the negotiated id, so it is unreachable
rather than withheld. Given the choice between omitting the key and inventing
one, DREAM omits it: an empty binary would read as a real answer. This closes
when rustls exposes the value upstream.

`ssl:update_keys/2` on a TLS 1.2 socket is a deliberate deviation rather than a
gap: OTP 29 crashes the calling process, while DREAM returns
`{error, not_supported}` and leaves the connection usable.

See the [`dreamvm-bif-ssl` scope](../crates/dreamvm-bif-ssl.md) for the exact
boundary.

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
see the [Rust-native NIF boundary decision](../decisions/0025-rust-native-nif-boundary.md).

Common native packages require a DREAM-native implementation or curated Rust/C
backend. Crypto, password hashing, JSON, regex, zlib, and zstd have first-party
surfaces, but that does not imply arbitrary third-party NIF binaries can load.

The selected C1 runtime does not register linked application Rust callbacks,
including DREAM-native `#[bif]` entries and Rustler shim NIFs. Its selected
resource and term codec tests do not establish end-to-end native deployment.
The [ported-NIF directory](../../examples/ported-nif/) retains only the stock
OTP Rustler oracle for a future selected port.

## Rust interoperability

The Rust SDK is active pre-1.0 work. Important current limits include:

- the default `dreamvm-native` feature set links the BEAM engine. Rust-only
  applications may disable default features and enable `native-processes` to
  omit bytecode execution, BIF implementations, ETS, ports, distribution, and
  code loading. The [native-process compile boundary](../design/native/native-process-capability-boundary.md)
  describes the exact dependency and runtime contract;
- named embedded VMs can configure distribution and EPMD, and `LocalCluster`
  can establish an in-process full mesh. The facade does not provide sparse or
  dynamic membership, production discovery, or an automatic reconnect loop;
- multiple embedded VMs share one OS process, allocator, native code, and
  process-wide host facilities. They provide independent VM state and lifecycle,
  not hostile-tenant or crash isolation;
- filesystem code paths and minimal bundles are load-only unless the embedder
  names applications with `VmConfig::start_application`; OTP and Elixir
  runtime profiles start their base applications automatically;
- graceful shutdown covers registered application masters and the kernel
  shutdown hook, but detached and unsupervised processes remain the host
  application's responsibility;
- Fiber sends and calls support remote pids and `{Name, Node}`, including
  distribution monitor cleanup on replies, cancellation, and node loss.
  With the BEAM engine enabled, `global` and `via` run their normal resolver
  callbacks before the operation resumes. A native-only runtime has no BEAM
  resolver and reports those destinations as unroutable.

The maintainer-level [Rust interop issue register](../process/rust-interop-known-issues.md)
contains the detailed evidence. The public surface remains subject to redesign
before 1.0.

## Upgrades and acceptance

Same-ERTS release handling and code change paths are implemented. Replacing the
emulator across ERTS versions is not supported. Current three-node acceptance
covers BEAM-only Phoenix and distribution behavior; see
[Rust interop acceptance](../reference/rust-sdk/acceptance.md). Native rollout
is not part of the selected C1 acceptance path.

`just preflight` fails before the suite when the pinned toolchains,
`cargo-nextest`, or Unix PTY support are unavailable. Direct Cargo runs of a
few network acceptance tests can still print `SKIP` when the host cannot
provide loopback or EPMD behavior. The strict `just acceptance` recipes reject
that output, so a skipped scenario cannot become release evidence.

## Performance

Compatibility and performance are separate questions. Current measurements,
known bottlenecks, and benchmark commands live under [docs/perf](../perf/README.md).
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
[test discipline](../stewardship/test-discipline.md).
