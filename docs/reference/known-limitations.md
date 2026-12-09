# Known limitations

Check the constraints that affect your dependencies, deployment, and choice of
Rust SDK features. Compatibility here is measured against Erlang/OTP 29.1.2.
The [feature overview](../features.md) covers supported workloads.

- [Common constraints](#the-five-most-likely-to-affect-you) and [installation](#availability)
- [BEAM compatibility gaps](#beam-compatibility-gaps) and [native extensions](#native-extension-compatibility)
- [Rust interoperability](#rust-interoperability) and [durable grains](#durable-grains)
- [Upgrades](#upgrades-and-acceptance) and [performance](#performance)
- [Unsupported features](#not-currently-supported) and [reporting a discrepancy](#reporting-a-discrepancy)

## The five most likely to affect you

1. **Installing the CLI and adding the SDK are separate steps.** A Cargo
   dependency gives your Rust program the SDK. For the `dreamvm` command, use
   a release binary or build it from source as described under [Availability](#availability).
2. **Check dependencies that ship a native library.** A compiled Erlang NIF
   needs a supported backend or a port from source. Check the
   [native extension options](#native-extension-compatibility) before packaging it.
3. **Rust callbacks that re-enter BEAM need owned arguments.** A callback
   that runs on the caller's pid can call back into BEAM or sleep, while BEAM
   retains control of that process's mailbox. Use a
   [native process](../guides/actors/04-process-homes.md) when Rust needs to receive messages itself.
4. **Choose the SDK features your code needs.** With default features off,
   `actors` runs Rust processes and `cluster` adds distribution. Running a
   compiled Erlang or Elixir module requires the BEAM engine. Check the
   [feature presets](configuration.md#composable-cargo-features-and-presets) for ETS and ports too.
5. **Allow for API and configuration changes before 1.0.** Test your
   application with the SDK and executable versions you plan to deploy,
   including the [upgrade path](#upgrades-and-acceptance).

## Availability

Install the CLI from GitHub Releases or build it from source. The
[installation guide](../guides/start/01-install.md) also shows how to add the public
`dreamvm` crate to a Rust application. On the deployment host, `dreamvm doctor`
can check the copied executable without a source checkout or BEAM toolchain.

For offline builds, provision the toolchains and cached packages on the build
host. `dreamvm build --locked` requires the relevant lockfiles (`Cargo.lock`,
`mix.lock`, `rebar.lock`, or `manifest.toml`). Use `--package-cache DIR` to
choose where the BEAM build tools look for cached packages.

## BEAM compatibility gaps

### Deep debugger inspection

With `+D`, the debugger can attach, set breakpoints, suspend a process, and
inspect its registers and stack. One difference matters when inspecting a
tail call to a built-in function. At a stop just before the function body,
DREAM has already released the caller's frame, so slots still visible in OTP
are unavailable. The [compatibility matrix](beam-compat-matrix.md) lists the
supported debugger operations.

### Optional OpenSSL crypto tail

Ed448, brainpool and binary elliptic curves, DSS, and RSA-X9.31 require a
build with the `c-openssl` Cargo feature, OpenSSL 3.x, and a C compiler.
Use `dreamvm doctor --compat` to check the running executable for
`c_openssl`. Regular expressions already run in the default build and in
`beam-core`. SLH-DSA remains unavailable even with OpenSSL enabled, as
listed in the [OTP parity gaps](otp-parity-gaps.md).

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

Classic `inet:info/1` includes the port's `input`, `output`, and `memory`
fields. The memory figure is a fixed value, so it cannot tell you how much
memory the socket uses. Use `inet:getstat/1,2` for traffic counters. The
averages can differ from OTP's, as described in the
[implementation differences](otp-implementation-differences.md).

On macOS, `inet:getifaddrs/0` and `net:getifaddrs/0` use the host's interface
list, including link-layer addresses. Classic `inet:ifget/2` can read an
interface's `hwaddr`. Classic `inet:ifset/2` skips IPv6 address changes on
macOS and continues processing the remaining options.

`socket:ioctl/2` supports `nread` and `atmark` on macOS and Linux. The modern
interface requests in `socket:ioctl/2,3,4` are available on Linux.

On macOS, `socket:open(Fd, #{domain => inet, dup => false})` returns
`{error,enotsup}` if the host cannot identify the socket behind the borrowed
descriptor. Use the default `dup => true` to let DREAM hold its own descriptor.

### Network namespace paths

On Linux, a `netns` option makes the runtime open the namespace path. `gen_tcp`,
`gen_udp`, `inet:getifaddrs/1`, `socket:open/4`, and `prim_net:getifaddrs/1` do
that off the scheduler. A path whose `open(2)` blocks, such as a FIFO, holds up
the calling process and one dirty I/O worker until the open returns. In a
deterministic simulation (`dreamvm test --sim`) it stalls the simulation.

On platforms without network namespace switching, such as macOS,
`socket:open/4` and `prim_net:getifaddrs/1` run in the current namespace.
Both enforce the caller's network permissions when `netns` is present.
`prim_net:getifaddrs/1` ignores the value on these platforms.

### Explicit Mix partition executable

DREAM puts an `elixir` compatibility link first on the VM's `PATH`, so Mix's
parallel dependency compiler finds the right child executable without extra
configuration. If an application explicitly sets
`MIX_OS_DEPS_COMPILE_PARTITION_ELIXIR_EXECUTABLE`, it must point to that
`elixir` link because DREAM selects the tool by its invoked name.

## Native extension compatibility

DREAM can run supported Rustler callbacks rebuilt from source. An existing
shared library compiled against Erlang's C NIF ABI cannot be loaded with
`erlang:load_nif/2`. For a dependency that uses one, check the
[Rustler compatibility report](rustler-compatibility-report.md) and
[shim API coverage](rustler-shim-ledger.md) before following the
[NIF migration guide](../guides/polyglot/07-migrating-rustler-nifs.md).

DREAM provides native implementations for common operations including crypto,
password hashing, JSON, regular expressions, zlib, and zstd. For your own Rust
code, a synchronous `#[bif]` can borrow its arguments for the duration of the
call. Use a reentrant `#[bif]` when you need to call BEAM on the same
pid, as shown in [Call back on the same BEAM process](../guides/polyglot/02-reentrant-bifs-and-closures.md).

Reentrant callbacks (`async fn`, `schedule = "fiber"`, or
`schedule = "thread"`) have the following constraints.

- Value arguments must implement `Decode` and be `Send + 'static`. Decode
  strings and bytes into owned Rust values. Borrowed `&str` and `&[u8]`
  arguments fail at compile time.
- BEAM retains the mailbox and its receive scan position. The Rust callback
  contexts omit `recv()`, `try_recv()`, and `node()`.
- Guards and `tracer_module` callbacks cannot invoke reentrant BIFs.
  `VmIsolate::capture_boot_image` also rejects a snapshot while an actor
  has an active cross-language call frame.

A synchronous Rust loop or blocking C call can outlive VM shutdown, even on
a dedicated worker thread. `Vm::stop` shares a deadline across supervisors,
applications, and the final drain. Scheduler joins and resource cleanup can
outlast the deadline in both `Vm::stop` and `VmIsolate::shutdown`. A timed-out
worker keeps its thread permit until its Rust work finishes.

## Rust interoperability

- **Runtime features.** Both the Rust-only `actors` profile and BEAM-enabled
  profiles expose `VmConfig::scheduler_topology`. The default `full` profile
  includes the BEAM engine. With default features off, add `beam-core` for
  bytecode, `ets` for tables, or `ports` for external programs. See the
  [SDK feature presets](configuration.md#composable-cargo-features-and-presets).
- **Embedded clusters.** `VmCluster` connects named VMs in one OS process
  with membership configured at startup. The default connects every pair.
  `VmClusterConfig::hub_tier` connects workers through a core mesh. Plan
  production peer discovery and reconnects separately from this helper.
- **Isolate quotas.** Embedded VMs share the host process, allocator, and
  native code. `VmIsolate` can limit memory, atom growth, and execution fuel
  and confine I/O. A native crash can still affect every VM in the process.
- **Copying large terms.** A term can refer to the same subterm many times.
  Copying it across a process boundary can expand each reference into a
  separate copy. A raised reason that exceeds the remaining isolate copy
  budget fails with `MemoryQuotaExceeded`, and linked processes and monitors
  see the script exit with `killed`. Messages within the isolate, explicit
  `exit/2` signals, and return values can still expand beyond that budget.
  Decoding a term into Rust can also copy the same binary repeatedly.
- **Application lifecycle.** Adding a filesystem code path or minimal bundle
  makes modules available to load. Use `VmConfig::start_application` to start
  an application. The OTP and Elixir runtime profiles start their base
  applications automatically. At graceful shutdown the VM stops supervision
  trees and signals tracked standalone processes. Put work that requires
  ordered cleanup under supervision.
- **Fiber destinations.** Fibers can send and call remote pids and
  `{Name, Node}` destinations. Resolving a `global` or `via` name runs BEAM
  callbacks, so a native-only runtime reports those destinations as unroutable.
- **Development reloads.** Under `dreamvm dev`, a dependency's first
  `load_nif/2` call can trigger a build on the calling scheduler. Use
  `--force-build` to build dependency crates at startup. Restart the dev VM
  after changing a resource layout generated by a user macro because the
  reload check reads the source before macro expansion. See
  [Dev reload and listener handoff](rust-sdk/dev-reload.md).

## Durable grains

The default `PartitionPolicy::Consistency` rejects turns on the minority side
of a network split. The experimental `PartitionPolicy::Availability` lets
those nodes keep serving requests on a branch, with these consequences:

- A purge advances the storage epoch. The built-in stores reject writes from
  an older epoch, including branches they had never seen before the purge.
  Purging one node cannot cancel a turn already executing on a disconnected
  node.
- After the network heals, a turn that tries to commit to a branch already
  merged into the main copy fails with `StorageError::BranchSealed`.
- On a Rust `GrainSpec` main copy using `ReentrancyPolicy::Interleave`, a
  branch turn can suspend while another turn changes the state and fails to
  save it. The suspended turn can then save that change.

## Upgrades and acceptance

A single node can apply an OTP release upgrade plan (`relup`) that keeps the
same Erlang runtime (ERTS) version, including a live application's
`code_change` callback. A plan that changes the ERTS version returns
`{error, no_erts_upgrade_path}`. Deploy a replacement executable for that
change. The [Mix release reference](operations/mix-releases.md#upgrades-and-rolling-replacement)
explains how to drain a node before replacing it.

Three-node acceptance tests exercise distribution and rolling BEAM code
reloads with live Phoenix sessions. A rollout that replaces executables
containing native Rust code still needs an application-level deployment test.

## Performance

Some filesystem calls can hold the calling scheduler on a slow disk. On Linux,
ordinary host reads and writes can use cached data immediately and send the
remaining work to a dirty I/O worker. Opening or reading a whole regular file
can also take this fast path. Closing a read-only regular file runs on the
scheduler. Host operations such as sync, truncation, and directory listings
can park the caller while a worker handles the I/O.

Operations such as `file:position/2`, `file:allocate/3`, renaming, and
changing permissions still run on the calling scheduler. In an isolate
confined to a host directory (`VfsProvider::PreopenDir`), opens, whole-file
reads, path information, and listings also run there. Deterministic
simulation runs file I/O inline to keep the schedule reproducible. To measure
the effect on your application, see [Performance and scheduling](../guides/observability-and-debugging/02-profiling-and-tuning.md)
and [Profiling](operations/profiling.md).

## Not currently supported

- General C NIF ABI compatibility.
- Containing hostile native code inside one OS process. An OS process or
  hypervisor boundary is needed for crash isolation.
- wxErlang and GUI runtime integration.

WebAssembly guest plugins, checkpointing and restoring a live process, and
bare-metal unikernels are also unsupported. For faster startup, the
[build command](dreamvm-cli.md) can embed a boot snapshot, compile BEAM code
ahead of time, and remove unreachable modules.

## Reporting a discrepancy

If DREAM and the pinned OTP release behave differently on the same input, keep
the smallest reproducer and compare both engines. A compatibility issue should
land with a differential test whenever possible. Start with the
[compatibility matrix](beam-compat-matrix.md),
[BEAM compatibility](../concepts/beam-compatibility.md), and
[Testing from BEAM](../guides/testing-and-sim/01-testing-rust-and-beam.md).
