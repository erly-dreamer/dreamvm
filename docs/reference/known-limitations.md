# Known limitations

DREAM is pre-1.0. This page lists the current user-visible gaps and
incompatibilities. For what DREAM can do today, including BEAM-only Phoenix
LiveView, distributed clusters, and Rust-driven BEAM applications, see
[DREAM features](../features.md).

Compatibility statements below use the OTP version pinned in `mise.toml`
(currently OTP 29.1.2). Pre-1.0 releases may refine public APIs and
configuration schemas; stability guarantees begin at 1.0.

## The five most likely to affect you

The rest of this page is exhaustive and ordered by subsystem. These five stop
the most people, so check them against your plans first.

1. **You build DREAM from source.** Nothing is published to crates.io and there
   are no prebuilt archives, so you need the source workspace (containing both
   `crates/dreamvm-*` and `crates/erly-*`). See [Availability](#availability).
2. **Existing C NIF binaries will not load.** DREAM implements no general C NIF
   ABI, so a dependency that ships a compiled `.so` needs a DREAM-native
   implementation or a curated Rust backend. Crypto, password hashing, JSON,
   regex, zlib, and zstd already have first-party surfaces. See
   [Native extension compatibility](#native-extension-compatibility).
3. **Same-pid reentrant `#[bif(typed)]` callbacks require owned arguments and
   leave mailbox reads to BEAM.** Lexical `#[bif]` functions run synchronously
   on the calling scheduler without re-entering BEAM; when Rust needs to call
   back into BEAM, run `$gen_call`, sleep, or access the process dictionary on
   the caller's own `Pid`, use a reentrant `#[bif(typed)]` (`async fn`,
   `schedule = "fiber"`, or `schedule = "thread"`). Reentrant BIFs accept only
   owned `Send + 'static` decoded arguments (no borrowed `&str` or `&[u8]`),
   omit `recv()`, `try_recv()`, and `node()` so BEAM owns mailbox demand, and
   cannot run in guards or `tracer_module` callbacks. Use a native `Service` or
   `Process` actor when Rust should own the mailbox receive loop. See
   [Calling Rust from BEAM](../guides/calling-rust-from-beam.md) and
   [Native functions](rust-sdk/native-functions.md).
4. **Pure-Rust `actors` profiles drop the BEAM engine.** Turning off default
   features (`actors` or `actors` + `cluster`) to get a Rust-only runtime also
   removes ETS, ports, code loading, and bytecode execution (use `beam-core`
   for a minimal embedded/sandboxed BEAM interpreter, or default `full` for
   complete OTP and Elixir). Budget for that before choosing a profile. See
   [Rust interoperability](#rust-interoperability).
5. **The Rust API will change before 1.0.** Pin a commit for anything you
   depend on, and expect to update. See
   [Upgrades and acceptance](#upgrades-and-acceptance).

## Availability

- DREAM is built from source. Crates are not published to crates.io and there
  are no supported prebuilt archives.
- The source workspace includes both `erly-*` and `dreamvm-*` crates under
  `crates/` and uses `mise.toml` for the tested Rust, Erlang, Elixir, and Gleam
  toolchains.
- **Assembly hermeticity:** `dreamvm build --locked` enforces committed
  `Cargo.lock` and BEAM lockfiles (`mix.lock`, `rebar.lock`, `manifest.toml`),
  and `--package-cache` redirects Hex, rebar3, and Gleam caches, while offline
  toolchain and cache seeding remains the build host's responsibility.

See [Installing DREAM](../guides/install.md) for the current supported path.

`dreamvm doctor` runs from a copied or assembled executable without the source
checkout or external BEAM tools. Its optional `--mise-toml FILE` check is for
contributors validating a source-development toolchain.

## BEAM compatibility gaps

### Deep debugger inspection

Debugger attachment, breakpoints, suspension, resume, breakpoint enumeration
(`breakpoints/1,3`), `breakpoint/3` verdicts (including per-module load-time
`{unsupported, Module}` snapshots via `toggle_instrumentations/1`), and
suspended-process register and stack inspection (`stack_frames/2`,
`peek_stack_frame_slot/4`, `xregs_count/1`, and `peek_xreg/3`) are available
when booted with `+D`. A process stopped before the body of a BIF it calls in
tail position has already released its frame, where OTP still shows that
frame's slots.

### Default regular-expression backend

The default `re` implementation uses the pure-Rust `fancy-regex` backend and
supports common lookaround, backreference, named-group, and conditional forms.
A small PCRE2-specific tail (`\X` graphemes, `(?R)` recursion and subroutine
calls, `(?(DEFINE))`, and the CR and any-Unicode newline modes) is rejected
with an explicit error rather than answered wrongly. Under `unicode`, the
default backend needs the whole subject to be valid UTF-8, so an invalid byte
before the `{offset, N}` start raises `badarg` where OTP still searches from
the offset.

Build with `--features c-pcre2` to enable the PCRE2 backend and close that
tail; `--features c-openssl` does the same for the exotic crypto tail, and
`--features c-backends` turns on both. All three are off by default, so the
ordinary build stays pure-Rust and single-binary. `c-openssl` needs OpenSSL 3.x
and a C toolchain; `c-pcre2` compiles bundled PCRE2 source and needs a C
compiler. `dreamvm doctor` reports which backends the running executable has.

Enabling them does **not** make DREAM OTP-parity-complete: SLH-DSA, wx, and the
other deferred rows in [OTP parity gaps](otp-parity-gaps.md) stay open. These
optional C-backed Cargo features are forwarded by the `dreamvm` CLI strictly as
opt-ins.

### SSL compatibility awaits end-to-end verification

DREAM loads OTP's `ssl.beam` and runs its connection processes over native
inet, socket, and crypto primitives. TLS listeners, handshakes, callbacks, and
close behavior need fresh end-to-end differential results before DREAM can
claim parity for them. See the
[`ssl` matrix row](beam-compat-matrix.md#security-and-crypto) and run the
focused SSL differentials when evaluating a TLS application.

### Non-Unix spawned-port options

On Unix, spawned ports support explicit `arg0`, descriptor 3/4 communication
through `nouse_stdio`, and fd-level `stderr_to_stdout` merging. Those options
are not yet portable to DREAM's other targets. In particular, Elixir
`System.cmd/3` calls using `arg0:` or `use_stdio: false` require Unix for now.

### Socket introspection edges

- `socket:info/1` on a closed modern socket retains a lightweight scalar
  metadata snapshot until VM shutdown rather than releasing it on reference GC.
- Classic `inet:info/1` omits ERTS C-port-internal `memory`, `input`, and
  `output` fields; use `inet:getstat/1,2` for traffic counters.

### Network namespace paths

A `netns` option on classic `gen_tcp`, `gen_udp`, and `inet:getifaddrs/1`
sockets enters the namespace on the calling scheduler thread. A path whose
`open(2)` blocks, such as a FIFO, stalls that scheduler, and the other
processes on it, until the open returns. `socket:open/4` and
`prim_net:getifaddrs/1` open the namespace off the scheduler, except in a
deterministic simulation (`dreamvm test --sim`).

### Explicit Mix partition executable

DREAM puts an `elixir` compatibility link first on the VM's `PATH`, so Mix's
parallel dependency compiler finds the right child executable without extra
configuration. If an application explicitly sets
`MIX_OS_DEPS_COMPILE_PARTITION_ELIXIR_EXECUTABLE`, it must point to that
`elixir` link, not directly to the `dreamvm` multi-call binary. Tool selection
uses the invoked basename.

## Native extension compatibility

DREAM does not implement the general C NIF ABI used by `erlang:load_nif/2`.
This is a permanent v0.x boundary, not a queued drop-in compatibility layer;
see [Rustler compatibility report](rustler-compatibility-report.md),
[Rustler shim compatibility ledger](rustler-shim-ledger.md), and
[Migrating NIFs](../guides/migrating-nifs.md).

Common native packages require a DREAM-native implementation or curated Rust/C
backend. Crypto, password hashing, JSON, regex, zlib, and zstd have first-party
surfaces, but that does not imply arbitrary third-party NIF binaries can load.

Linked lexical `#[bif]` functions, dirty `#[bif(typed)]` functions, same-pid
reentrant `#[bif(typed)]` functions (`async fn`, `schedule = "fiber"`, and
`schedule = "thread"`), and supported Rustler normal/dirty callbacks execute
directly inside DREAM. External consumer tests load a real wrapper through the
public VM builder and check return values, exceptions, resource identity,
reload rejection, and independent VM activation. Borrowed lexical values remain
confined to synchronous lexical callbacks. The stock OTP Rustler oracle
(`acceptance/rustler_oracle/`) exercises a broader compatibility corpus; see
[Native functions](rust-sdk/native-functions.md) for the supported callback
boundary.

Remaining boundaries for same-pid reentrant `#[bif(typed)]` callbacks:

- **Owned arguments only:** reentrant `#[bif(typed)]` value parameters must be
  owned, `'static + Send` `Decode` values; borrowed parameters such as `&str`
  or `&[u8]` are rejected at compile time.
- **BEAM-owned mailbox and scoped context:** `BifAsyncCtx`, `BifFiberCtx`, and
  `BifThreadCtx` intentionally omit `recv()`, `try_recv()`, and `node()` so
  mailbox demand stays owned by BEAM and unread messages plus the `receive`
  scan position remain untouched across reentrant calls.
- **Guard and tracer call sites:** guard expressions (`when m:f(X)`) and
  `tracer_module` callbacks cannot invoke reentrant BIFs.
- **Snapshot capture boundary:** VM and isolate boot snapshots
  (`VmIsolate::capture_boot_image`) reject actors that currently have active
  cross-language frames on their call stack.
- **Non-terminating synchronous Rust code:** a stuck synchronous Rust loop or
  blocked C FFI call (including inside a `schedule = "thread"` BIF) cannot be
  preempted forcibly in-process, so hostile untrusted workloads require a
  separate OS process boundary. `Vm::stop` runs supervisor and application
  shutdown before the core starts its bounded drain deadline, and both
  `Vm::stop` and `VmIsolate::shutdown` perform scheduler thread joins and
  resource cleanup outside that drain deadline. Timed-out worker threads are
  detached cleanly, and each worker releases its pool permit only when the
  worker body and its Rust guards finish (before OS thread-local destructors
  run).

## Rust interoperability

The Rust SDK is active pre-1.0 work. Important current limits include:

- the default `full` profile links the BEAM engine. Pure-Rust applications
  may disable default features and enable `actors` (local supervised actors) or
  `actors` + `cluster` (TCP Erlang distribution) to omit bytecode execution,
  BIF implementations, ETS, ports, code loading, and `corosensei` fibers, while
  `beam-core` enables a synchronous embedded BEAM interpreter. See
  [Rust SDK reference](rust-sdk/README.md) and
  [Composable Cargo features and presets](configuration.md#composable-cargo-features-and-presets)
  for the exact dependency and runtime contract;
- pure-Rust `actors` VMs do not expose a BEAM scheduler-topology builder;
- named embedded VMs can configure distribution and EPMD, and `LocalCluster`
  can establish an in-process full mesh. The facade does not provide sparse or
  dynamic membership, production discovery, or an automatic reconnect loop;
- multiple embedded VMs share one OS process, allocator, native code, and
  process-wide host facilities. Configuring a VM with `VmIsolate`
  enforces per-isolate memory quotas, atom-delta caps, reduction fuel, and
  default-deny virtual I/O, while hardware side-channel or crash isolation
  against actively hostile native workloads still requires a separate OS
  process/VM boundary;
- terms that leave a process inside an isolate are copied term by term, as
  in OTP, so a term built from many references to the same subterm is
  expanded in full. A raised reason is kept in a few expanded copies on its
  way to the caller. When they do not fit in what the memory quota has left,
  copying stops at the quota: the call fails with `MemoryQuotaExceeded`, and
  processes linked to or monitoring the script see it exit with `killed`. A
  raised reason can therefore use only about a third of the remaining quota.
  Messages sent between
  processes inside the isolate, exit signals sent with `exit/2`, and a
  script's return value are still copied in full without that stop, and
  decoding a result into Rust values copies every reference to the same
  binary separately. Treat scripts that can build such terms as untrusted
  input for host memory, or run them in a separate OS process;
- filesystem code paths and minimal bundles are load-only unless the embedder
  names applications with `VmConfig::start_application`; OTP and Elixir
  runtime profiles start their base applications automatically;
- graceful shutdown stops the applications `start_application` booted, in
  reverse order, and supervision trees started from Rust, but detached and
  unsupervised processes remain the host application's responsibility;
- Fiber sends and calls support remote pids and `{Name, Node}`, including
  distribution monitor cleanup on replies, cancellation, and node loss.
  With the BEAM engine enabled, `global` and `via` run their normal resolver
  callbacks before the operation resumes. A native-only runtime has no BEAM
  resolver and reports those destinations as unroutable;
- under `dreamvm dev`, a Rust crate that is first built when its module calls
  `:erlang.load_nif/2` (for example a dependency's crate without
  `--force-build`) compiles during that call, which holds the scheduler running
  it until the build finishes. The project's own crates, and dependencies under
  `--force-build`, are built at startup instead;
- `dreamvm dev` checks resource layouts across reloads from the crate's source
  as written: a layout change inside a type that a user macro generates is not
  detected, so restart `dreamvm dev` after changing one. See
  [Dev reload and listener handoff](rust-sdk/dev-reload.md).

The public Rust SDK surface remains subject to redesign before 1.0.

## Durable grains

Purging a grain (`Node::evict_and_purge_grain`) fences ordinary writers, but it
does not stop a turn that is already running on a minority branch under
`PartitionPolicy::Availability`. That turn can still write its branch record
after the purge returns. Grain types that need a purge to be final should keep
the default `PartitionPolicy::Consistency`, which rejects minority turns.

`PartitionPolicy::Availability` (`partition => availability`) is experimental.
The default `PartitionPolicy::Consistency` is the recommended policy. With
`Availability`, these cases can count an update twice or lose one:

- A call or cast that a cut-off node accepted just before the network healed
  runs on its branch. If it commits after the branch was already merged, which
  the healed node starts doing as soon as it is back in the majority, it fails
  with `StorageError::BranchSealed` instead of being merged.
- A Rust `GrainSpec` main copy cut off from the majority with
  `ReentrancyPolicy::Interleave` can run a branch turn that suspends while
  another branch turn fails to save the branch. The suspended turn can then
  save the failed turn's change.

## Upgrades and acceptance

Same-ERTS release handling and code change paths are implemented. Replacing the
emulator across ERTS versions is not supported. Current three-node acceptance
covers BEAM-only Phoenix and distribution behavior; see
[Testing from BEAM](../guides/testing-from-beam.md). Multi-node native rollout
is not yet covered by the acceptance suite.

`just preflight` fails before the suite when the pinned toolchains,
`cargo-nextest`, or Unix PTY support are unavailable. Direct Cargo runs of a
few network acceptance tests can still print `SKIP` when the host cannot
provide loopback or EPMD behavior. The strict `just acceptance` recipes reject
that output, so a skipped scenario cannot become release evidence.

## Performance

Compatibility and performance are separate questions. For performance guidance,
boundary costs, and profiling workflows, see
[Performance and scheduling](../guides/performance.md),
[Rust SDK performance](rust-sdk/performance.md), and
[Profiling](operations/profiling.md). Do not use an old milestone ratio or a
microbenchmark as a general workload claim.

A file read or write first takes what it can without waiting on the disk,
so data already in the operating system's page cache is read or written on
the scheduler at the cost of an ordinary read or write. A read or write that
would wait on the disk, and opens, closes, syncs, truncation, whole-file
reads, path-based file information (`file:read_file_info/1,2` and
`file:read_link_info/1,2` on a file name), directory listings, and
`socket:sendfile/2,3,4,5` from a disk file run off the scheduler while the
calling process waits, as OTP runs them on its dirty I/O schedulers. A
deterministic simulation (`dreamvm test --sim`) runs them on the scheduler so
its schedule stays reproducible. The other `file` operations OTP runs on its
dirty I/O schedulers run on the asking process's scheduler: `file:position/2`,
`file:allocate/3`, `file:advise/4`, information about an open file,
renaming, linking, deleting, making directories, reading links, changing
permissions, owners, or times, and the working directory calls. In an
isolate whose files are confined to a host directory
(`VfsProvider::PreopenDir`), opens, whole-file reads, file information, and
listings also stay on the scheduler. On a slow filesystem, one of these that
waits on the disk can delay the other processes on that scheduler until it
returns.

## Not currently supported

- General C NIF ABI compatibility.
- Hardware/OS-level hostile-tenant isolation inside one OS process (`VmIsolate`
  provides memory quotas, fuel preemption, atom-delta bounds, and virtual I/O
  confinement within one process; untrusted side-channel or crash boundaries
  still require an OS or hypervisor sandbox).
- wxErlang and GUI runtime integration.

WebAssembly guest plugins, live mid-flight process checkpoint/restore, and bare-metal
unikernels are not currently supported features (build-time `.rodata` boot snapshots via
`dreamvm build --snapshot`, `.text` AOT compilation via `--codegen aot|aot-only|aot-closed`,
and `.beam` tree-shaking via `--shake=modules|deep` are supported; see
[CLI reference](dreamvm-cli.md)).

## Reporting a discrepancy

If DREAM and the pinned OTP release behave differently on the same input, keep
the smallest reproducer and compare both engines. A compatibility issue should
land with a differential test whenever possible. Start with the
[compatibility matrix](beam-compat-matrix.md),
[BEAM compatibility](../concepts/beam-compatibility.md), and
[Testing from BEAM](../guides/testing-from-beam.md).
