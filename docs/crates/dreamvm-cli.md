# `dreamvm-cli`

The ordinary CLI installs the sole qualified allocation-origin provider
around its selected backend. The private measurement selector is removed;
see the [CPU qualification](../perf/runs/allocation-origin-cpu-2026-10-09.md).

The `run` path creates its original allocation account before facade
construction and supplies it to every seeded scheduler. Loading, runtime drive,
result formatting and teardown retain that owner. The daemon retains its own
original construction account through primary future polling and sibling
thread drive, parking and final field destruction. Both certify their original
account against the exact installed global instance before VM allocation.
Library constructors alone certify no embedding adapter.

With `test-observability`, the `dreamvm_cli::effect_counts` debug target can
report each stopped worker's existing thread-local effect counters at the same
boundary as its runtime snapshot. Each report names its scheduler; it is not a
scheduler-set sum. Routed publications distinguish compact transport from general
detachment, and scalar intake reports the kind of its following boundary.
The ordinary executable omits the observation and report.

Layer: 9

`dreamvm-cli` is DREAM's process-level composition crate. It provides the
`dreamvm` executable and a small Rust library used by application executables
generated with `dreamvm build`.

The stock executable is a DREAM application with no custom native Rust code.
It is not a special kind of VM. Another Rust application can use the embeddable
[`dreamvm`](dreamvm.md) API, expose the same commands or different ones, and
still run the same VM implementation.

The launcher resolves the selected `init:script_name/0` boot path against the
boot working directory before BEAM execution. Later directory changes do not
alter this startup value, matching OTP's saved boot-directory semantics.

## Targets and public assembly seam

The Cargo package has two targets:

- `dreamvm_cli`, a library containing command parsing and process-level
  orchestration;
- `dreamvm`, a three-line binary that calls `dreamvm_cli::run()`.

Generated application binaries use the library target instead of copying its
command implementation. The public seam consists of:

- `run()` for the stock executable;
- `dispatch_compat_tool_with_bundle()` for a custom Rust executable which
  exposes bundled language tools to its embedded VMs;
- `compiled_runtime_bundle()` for binding a runtime profile to the OTP and
  Elixir archives compiled into the executable;
- `register_build_info()` for generated build provenance;
- `build_bif_table()` for the first-party and linked-in BIF inventory; and
- re-exported runtime bundle, embedded application, and build provenance types
  used by generated `main.rs` files.

This seam exists for executable assembly. The supported Rust authoring facade
is [`dreamvm-native`](dreamvm-native.md), and direct VM embedding belongs to
the [`dreamvm` crate](dreamvm.md).

## Command surface

The command parser in `src/lib.rs` is authoritative. Keep the user-facing
[command-line guide](../reference/dreamvm-cli.md) in step when commands or exit
behavior change.

`inspect native-costs` reports declarations from the canonical stateless and
process inventories without executing their bodies. It is declaration
inspection, not automatic calibration or permission to derive BEAM reductions
from hardware counters. Native callback measurement must use a real process
context and the same semantic call boundary as its application consumer.

The `erl` compatibility path preserves the group-leader device's formatter
failure boundary. Unicode `~tc` accepts raw integer chardata inside `io_lib`,
but a negative integer, surrogate, or value above U+10FFFF fails the device
conversion with `{error, format}`, which `io:format/2` exposes as `badarg`; the
rejected request emits no partial stdout. The native request trap preserves the
public `io` frame, original arguments, and EEP-54 device cause across resume.
An unhandled `-eval` exception is evaluated through the boot driver's direct
scan/parse/eval helper and exits 1 rather than being converted to a successful
`{error, String}` return followed by the no-shell serve loop. Distributed
launches keep that boot-driver process tracked while the serve loop services
node work, so the same failure terminates a named node instead of disappearing
as an unobserved worker exit. Failure diagnostics preserve the original
expression bytes.

| Command | Responsibility |
| --- | --- |
| `run` | Load a `.beam` file or resolve a module on the code path, call one export, and print the returned Erlang term. |
| `inspect chunks`, `inspect atoms`, `inspect ir` | Inspect BEAM structure or DREAM's lowered IR without running the module. |
| `inspect native-costs` | Report the native cost declarations linked into this exact executable without invoking their bodies. |
| `daemon` | Start a long-lived VM, optionally as a distributed node, and own its process lifecycle. |
| `erl` | Start the daemon path with the interactive Erlang shell enabled. |
| `crashdump` | Decode a DREAM CBOR or OTP text crashdump and print JSON. |
| `cluster ping`, `nodes`, `status`, `app-status`, `global-converge`, `rpc` | Probe live nodes through real Erlang distribution connections. |
| `doctor` | Check the selected runtime payload, build provenance, and local node prerequisites. |
| `erlc`, `escript`, `ct_run`, `dialyzer`, `typer` | Run the corresponding Erlang modules on DREAM. |
| `elixir`, `elixirc`, `iex`, `mix` | Run the corresponding Elixir modules on DREAM. |
| `link` | Create compatibility command entries for the current executable. |
| `new --native`, `--erlang`, `--elixir`, `--gleam` | Create a copyable Rust-only or mixed-language project. |
| `build` | Assemble selected Rust and BEAM projects into an application-specific executable. |
| `lint` | Scan native Rust source for DREAM-specific mistakes. |

`run` parses its integer, atom, proper-list, and tuple arguments into portable
ETF semantic values using an explicit parser work stack. The existing selected
scheduled entry validates and builds those sources under the destination VM's
identity domain before process publication. Before admitting the entry, `run`
uses the canonical `BootExecutor` to call `dreamvm_user_io:ensure_kernel_io/0`
on that same private scheduler. Boot-driver admission installs the registered
`user` group leader on the private entry candidate, so children inherit the
normal I/O authority without a postpublication process mutation. Bootstrap
and admission failures propagate through the existing typed facade result.
The CLI owns no temporary VM term
or atom-index space, and result formatting consumes the returned canonical
`OwnedTerm` through the existing ETF conversion boundary. With an embedded
OTP archive, formatting executes the actual `io_lib:format/2` through the
same semantic scheduled entry, preserving OTP line wrapping.

`inspect ir` lowers directly to DREAM's portable module image. It resolves
function names through that image's canonical atom coordinates and creates no
VM atom table or executable owner. Runtime startup separately activates the
complete portable module cohort and reports a typed startup error if exact
activation or direct entry admission fails.

The `crashdump` OTP-text path preserves atom identity rather than the source
display token. For example, `'X'` and `'\\'` in `erl_crash.dump` become
JSON strings `"X"` and `"\\"`; quote delimiters and escapes do not leak into
operator output. Binary acceptance uses erly's pinned real OTP `minimal.dump`
fixture to keep that contract aligned with the format parser.

Do not duplicate every flag here. `dreamvm <command> --help` defines the live
surface; the command-line guide explains ordinary use, and the
[`dream.toml` reference](../reference/dream-toml-schema.md) documents persistent
configuration.

A standalone `run` entry preserves an explicit node halt status through the
facade's scoped execution thread and uses the same OS-status mapping as the
`erl` launcher. It emits no returned value or scheduler-fault diagnostic for a
halt. Ordinary numeric process exits remain exceptions, not requested statuses.

Elixir CLI tools classify their raw user arguments before adding generated
standard-library paths. Their launch state preserves that provenance through
boot, so default tools can activate the core cohort while customized paths,
emulator options and release VM arguments retain ordinary lazy loading.

## Ownership boundaries

This crate owns:

- top-level argument parsing, help, exit status, and stdout/stderr behavior;
- executable-basename dispatch for compatibility command names;
- composition of configuration, code paths, runtime payloads, schedulers,
  node services, logging, boot scripts, applications, and shutdown handling;
- Tokio runtime ownership for commands that drive asynchronous node or
  distribution work;
- language-tool launcher prefixes and their CLI compatibility behavior;
- the project starters and assembly driver that emit copyable Rust-only,
  rebar3, Mix, and Gleam projects;
- invocation of Cargo and configured BEAM build tools during assembly; and
- the native-source lint command and the warn-only lint pass used by
  `dreamvm build`; and
- read-only, executable-specific composition of the stateless, process, and
  environment native-registration inventories for `inspect native-costs`; and
- the default composition's hidden, stateless-only native measurement subject
  used by maintainer instrumentation, including its observation and outcome
  refusal boundary.

BEAM startup validates registered native imports against callable exports.
A missing export in a loaded module fails boot; an import whose module is not
yet loaded is warned and deferred for validation when that module loads. This
path does not report typed app-env registrations. `inspect native-costs`
reads the lexical stateless and process registration inventories without
invoking those callbacks.

The following concerns belong elsewhere:

| Concern | Owner |
| --- | --- |
| Embeddable VM behavior | [`dreamvm`](dreamvm.md) and the runtime crates below it |
| Configuration schema, validation, and precedence | [`dreamvm-config`](dreamvm-config.md) |
| Runtime and application archive validation | [`dreamvm-code-server`](dreamvm-code-server.md) |
| Deterministic application archive packing | [`dreamvm-build`](dreamvm-build.md) |
| Scheduler and process semantics | [`dreamvm-sched`](dreamvm-sched.md) and [`dreamvm-process`](dreamvm-process.md) |
| Erlang distribution and node coordination | [`dreamvm-distribution`](dreamvm-distribution.md) and [`dreamvm-node`](dreamvm-node.md) |
| Log records, sinks, and crashdump encoding | [`dreamvm-logging`](dreamvm-logging.md) |
| Native Rust authoring ergonomics | [`dreamvm-native`](dreamvm-native.md) |
| Versioned OTP-style installation tree | `cargo xtask install`; see [Installing DREAM](../guides/install.md#otp-style-release-tree) |

The CLI may read files and construct overrides, but it must not reimplement
`dreamvm-config` precedence. It applies the resolved configuration once at the
composition boundary. Likewise, it decides whether to start an embedded EPMD,
but the EPMD protocol implementation and node registration stay in erly and
`dreamvm-node`.

SIGUSR1 and the panic hook retain the scheduler crate's cooperative crashdump
handle. Live capture therefore includes every scheduler that answers before
the configured deadline. A scheduler panicking on the calling thread is not
queried; healthy siblings can still contribute without waiting on the faulted
owner.

## Runtime composition

### Runtime bundles

`RuntimeBundle` is the immutable payload installed into VMs created by one CLI
invocation. Its profile is one of:

- `minimal`, with no OTP or Elixir runtime archive;
- `otp`, with the selected OTP archive; or
- `elixir`, with both OTP and Elixir archives.

An application bundle may accompany any profile. Bundle construction validates
the selected profile, archive layout, paths, duplicate entries, application
identity, `.app` metadata, and size bounds before the payload reaches a VM.
Clones share immutable archive bytes. Runtime payload selection and code-path
state are not stored in a process-global bundle registry.

The default `dreamvm` executable derives its profile from its compiled Cargo
features and carries an empty application bundle. An executable produced by
`dreamvm build`:

- links each declared native crate so its BIF registrations enter the
  inventory;
- records the runtime profile, target, lockfile, exact runtime archive digests,
  applications, and native crates with their explicit `rustler_shim` choices
  in `dreamvm:build_info/0`;
- exposes linked Rustler module, NIF schedule/cost, and automatic resource
  metadata through `inspect rustler-compatibility`;
- constructs an immutable application bundle from embedded archives; and
- passes that payload and the same generated runtime expectation to
  `run_with_bundle_and_runtime_identity()`.

That generated entry derives live profile and archive provenance from the
bundle instead of trusting the build stamp as runtime authority. It derives
the live code-affecting feature set independently from the features compiled
into the generated executable, rather than copying the expectation. It threads
the resulting bundle-bound input through `run`, daemon, OTP-tool, peer-child,
and compatibility entry points. Each VM completes the identity from its actual
BIF table. The stock CLI carries no expectation.

When an input finalizes, the CLI composition root also supplies
the Cranelift backend's stateless native-code service factory. Each VM
constructs one opaque service owner after its actual BIF table exists and
moves it into the shared scheduler environment. Scheduler siblings reuse that
environment; they do not construct per-scheduler stores. Separate VMs retain
separate store, worker, map, and accounting lifetimes. Ordinary builds supply
lifecycle and preparation without a generated executor. The direct backend
`execution-word-jit` feature pairs that same original service with the selected
resident executor for qualification. It remains off by default, with no facade
feature forwarding. Runtime identity records the backend's actual compiled
feature rather than inferring it from CLI features. With that direct feature,
ordinary bundle launches retain actual bundle and feature facts for the same
final BIF/helper/capability join. Generated launches retain exact expected
identity checks. Feature-off ordinary launches and inexact generated inputs
construct no service.

Generated application startup consumes the catalog's runtime identity metadata.
The generated catalog contains no linked executable descriptors or entry
addresses. Object files, manifests, and provenance remain offline inspection
outputs; the generated build script grants no legacy object-linking authority.

The generator copies the distribution executable's exact OTP ZIP, paired OTP
BootImage, and optional Elixir ZIP into `.dreamvm/runtime`. It writes relative
Cargo environment configuration for the extracted `dreamvm-cli` build script.
Rebuilding a copied or ejected project therefore does not rediscover an ambient
language installation, repack different runtime bytes, or repeat image
lowering.

A source distribution stores exactly the 202 OTP BEAM entries selected by the
pinned no-dot boot script and Deflates every other OTP entry. This measured
policy is the default; `DREAM_EMBED_OTP_ZIP_POLICY=deflated` selects the compact
all-Deflated alternative. A configured or generated archive remains
byte-authoritative and is never silently repacked to match either selector.

ADR 0039 reserves a separate BootImage paired with the finalized runtime ZIP.
When `embedded-otp` is enabled, the CLI build script derives the exact no-dot
`primLoad` set from that finalized ZIP, lowers every selected module with the
production BIF table, and emits `embedded_boot_image.bin` beside
`embedded_otp.zip`. The selection is not hardcoded: a missing, malformed,
unlowerable, or unencodable selected entry fails the build, and the image
records the digest of the exact compressed ZIP bytes.

OTP and Elixir profiles carry those bytes beside their archive, but production
`RuntimeBundle`s leave them detached; the minimal profile carries no image.
Ordinary raw-BEAM code-path selection is therefore the production path. The
explicit internal comparison retains structural, schema, release, archive,
module, and symbolic-binding rejection before live mutation. The quiet-host
comparison found image activation slower than the same executable without
attachment, with more instructions and peak RSS. Do not extend or describe it
as an accelerator. Dormant production and generated-project carriage awaits
removal or redesign. `dreamvm-boot-image` owns the envelope and the code server
owns exact-source admission and fallback.

The maintainer cold-start rig explicitly attaches that optional image and
compares it with the production image-detached path in the same executable. It
also runs lightweight real Erlang, Elixir, and warmed Gleam commands through
the same hashed executable. Those rows are evidence instrumentation rather
than latency guarantees or user-facing image controls.

`doctor` hashes those carried bytes independently and compares them with the
generated provenance. The `minimal` profile records no runtime archive, `otp`
records the OTP archive, and `elixir` records both OTP and Elixir.

Native crate entries may enable an explicit list of Cargo features and disable
the crate's default features. The generated dependency keeps that selection
alongside the registry, Git, or path source; the build manifest digest records
the exact configuration.

Until DREAM's public Rust packages are published, generated projects resolve
an external path-native crate's `dreamvm-native` dependency from the source
bundle carried by the CLI. When that crate directly depends on the public
`dreamvm-liveview` companion, the generator resolves it from the same bundle.
This source substitution is limited to those public authoring packages; it
does not make internal runtime crates available to applications.

See [Building a mixed Rust and BEAM application](../reference/rust-sdk/assembly.md)
for the supported manifest and deployment workflow.

### Daemon and node lifecycle

Synthetic start-apps instructions call the existing boot support checked
application helper. Requested application startup must succeed before daemon
readiness; an OTP normal error return becomes a typed boot failure carrying
the original reason. Generic release boot Apply semantics remain unchanged.

Daemon I/O startup with a selected OTP source admits its stdlib path after
configured paths, including headless launches. An intentional minimal bundle
without an OTP source retains its configured-only path. The shipped I/O
servers use ordinary BEAM lists, proplists, and Unicode code. Broader OTP application paths
retain their shell, boot, flag, and application-bundle admission rules.

The selected headless OTP user module sends the standard-error encoding request
through `io:setopts/2` after the kernel starts `standard_error`. It applies the
kernel encoding override or the resolved host locale before registering `user`.
The postboot `ensure_kernel_io/0` fallback uses a private minimal constructor
when no user process exists, preserving bundles without OTP `io` or application
modules. The probe captures its initial common-module sample before printing
its first output, then compares that sample and the later loaded-module trace
behavior with pinned OTP.

Where the code lives, under `src/daemon_cmd/` (`src/daemon_cmd.rs` keeps the
module doc, the launcher statics and logging macros, `DaemonArgs`, the tool and
daemon entry points, `DaemonError`, `run_inner` and `run_node`):

- `erlexec.rs`: the `erlexec` launcher grammar: args files, mode flags and
  compat-flag support.
- `config.rs`: release layout, configuration resolution, logging levels and
  `vm.args`.
- `cookie.rs`: cookies, the banner, EPMD and static or remote-shell
  distribution start.
- `resources.rs`: scheduler counts, async threads, atom table and the
  `+S/+A/+t` VM flags.
- `sys_config.rs`: `sys.config`, `-configfd` and environment-tuple ingestion.
- `code_path.rs`: code path assembly and OTP source discovery.
- `init_args.rs`: boot flags, host qualification, deferred remote shells and
  init arguments.
- `shim.rs`: the `-s/-run/-S/-eval` shim and dynamic-distribution worker lane,
  retaining a scoped `Scheduler::drive_context()` across multi-slot loops so VM
  globals are installed once per drive span rather than per slot.
- `boot.rs`: environment seeding, the boot executor, boot scripts and start
  apps.
- `kernel_io.rs`: kernel I/O processes and custom `-user` starts.
- `hosts.rs`: native file, io, code, global and net_kernel host installs.
- `serve.rs`: the serve loops, signal-driven drain and halt settlement under
  the same scoped `drive_context()`.
- `on_demand.rs`: on-demand `net_kernel:start` distribution.
- `signals.rs`: shutdown signals, the break menu, OOM and crash dumps, and
  `sd_notify`.
- `tests.rs`: the module's unit tests.

The daemon path is the executable's long-lived composition root. In broad
order it:

- resolves `dream.toml`, environment, command-line, `vm.args`, release layout,
  and runtime flags through `dreamvm-config`;
- assembles the selected runtime and application bundles, builds the scheduler,
  and configures its logging backend;
- collects `.app`, `sys.config`, and `-Application Key Value` command-line
  environment values, then assembles and installs the code path;
- resolves the selected installed or embedded OTP runtime independently from
  ordinary code-path population and publishes its complete ERTS preloaded
  wrapper cohort as executable current before any BEAM admission;
- ensures the VM-local `erl_prim_loader` persistent config through the shared
  scheduler authority at that post-code-path point, before init or boot
  preparation;
- builds the optional distributed node;
- runs boot scripts and requested applications;
- starts health probes and reports readiness when configured;
- drives scheduler, distribution, signal, and reconnect work; and
- unregisters the node and shuts down on process termination.

The daemon constructs and drives the primary scheduler on one dedicated
`dreamvm-sched` OS thread. Boot scripts, synchronous `-eval`, `-s`, and
`-run` actions, the steady-state drive loop, and scheduler destruction all
remain on that thread. This is required for native fibers: their coroutine may
be polled during boot and must never move to another OS thread afterward.
Tokio workers remain available for asynchronous I/O, signals, and shutdown
coordination; they do not own scheduler state.

The daemon's Tokio runtime is the VM's async I/O pool. Its worker count follows
the explicit `+A` flag, then `ERL_THREAD_POOL_SIZE`, then OTP's default of one.
An explicit `+A` outside 1 through 1024 fails startup; the inherited or
`-env` pool size is clamped to that range after OTP's decimal-prefix parsing.
Boot and every scheduler drive thread enter this same runtime handle, so
`erlang:system_info(thread_pool_size)` observes the built pool directly.

For an interactive boot that evaluates `.erlang`, the CLI asks the scheduler
to arm its VM-local init-started transition before shell processes run. After
the startup file finishes, it asks that same scheduler to complete the
transition. The CLI retains no gate handle and performs no resident lookup or
message delivery; the scheduler owns subscriber validation, `{init, started}`
delivery, wakeup, and the no-lost-wakeup ordering.

The nondefault `test-observability` feature forwards scheduler, process,
collection and map-update counters into the
assembled-host boundary. A `dreamvm build` executable
inherits this feature only when the build-command executable itself was
compiled with it. On the non-distributed daemon path, each scheduler thread
returns one stopped snapshot carrying useful and normal process slots, park
attempts, cross-home process signals, monitor, alias, receive-timer and
selective-receive counts, collection requests and movement,
interpreter and native map-update work.
Ordinary running-process collections additionally separate X-register,
Y-stack, and other root slots, with their collection count and maximum extents.
Collection state is thread-local, so each scheduler takes it before
returning.
The owner cannot recover it after joining the thread. The owner joins fresh
and shim-created
siblings before merging snapshots. The report retains each snapshot in
scheduler-index order as well as the merged totals, so load, movement, and
cross-home work remain visible. If
`DREAMVM_PERF_RUNTIME_JSON` names an absolute path, completed shutdown writes a
deterministic `dreamvm-runtime-observation-v1` JSON report there. Missing
scheduler snapshots mean a bounded join detached. That shutdown warns and
skips both the VM-global consume/reset and the report rather than racing a live
producer or publishing partial data. Inconsistent accounting and output
failures fail loudly after a complete stop.

The report also carries one VM-global explicit code-service aggregate rather
than one row set per scheduler. Each daemon path retains one observer handle,
proves that the primary and every sibling scheduler returned a stopped
snapshot, waits for every reserved service worker, then consumes and resets
that handle once. The JSON states terminal
conservation and saturation alongside fixed operation, fallback, worker,
module-batch, lock, and elapsed-wall-time fields. Duration sums may overlap
across concurrent work and are not CPU or integrated-share measurements.

Map-update rows are fixed by backend, assoc versus exact operation, and flat,
HAMT, or non-map source. Each attempt records exactly one completed,
deoptimized, failed, or aborted terminal plus a fixed source-size bucket. The
report also carries source and update cardinalities, heap-backed temporary
scratch buffers, output-builder buffers, each class's capacity-derived
requested payload bytes, and logical source entry transfers into output
builders. The neutral builder class covers assoc buffers that may promote
beyond flat as well as exact-flat buffers retained by the output. Requested
bytes exclude allocator metadata, detached HAMT payloads, and RSS. Logical
transfers do not claim payload graph copies or reference-count operations.

The collection section covers runtime passes because process heaps are owned
and collected on scheduler threads.

This observer deliberately excludes the configured distributed-daemon path.
That path has different scheduler ownership and is not used by the assembled
Phoenix saturation rig. The feature adds plain counter increments and
observation branches to the observed scheduler and process paths, so its report
attributes a matched diagnostic run and must not be used as the headline
throughput leg. Without the feature, generated manifests omit it and the daemon
has no output path check, snapshot carriage, aggregation, or file write.

The immutable atom table is selected before scheduler construction. An
explicit `+t` value is validated through `AtomLimit` and wins over the cgroup
memory advisory; without `+t`, the advisory may choose a smaller checked
default. The scheduler and every worker then share that exact table. Atom
capacity cannot be corrected after boot by mutating another runtime setting.

Boot admits one allocation accounting owner before constructing that atom
storage. The resource snapshot carries the same owner to the scheduler thread;
each node-future poll enters it and restores the preceding scope before
suspension. Health listeners and their connections, boot and shutdown signal
watchers, and live signal handlers retain that same System context for each
poll and cancellation drop. Successful runtime teardown enters the original
context after the node future finishes; fatal boot preserves its existing
destructor-skipping exit policy. The ordinary CLI observes its actual global
provider and certifies this original owner before atom and runtime construction.
Sibling threads enter the same System context around their complete drive,
endpoint, parking and owned destruction lifetime.

`+zdntgc SECONDS|infinity` sets the VM's node-entry retirement delay before
startup work runs. The default is 60 seconds, and finite values range from zero
to 100 000 000. `erlang:system_info(delayed_node_table_gc)` reads that same
setting. Retained external identities, pending setup, and connected peers keep
their entries live regardless of the configured retirement delay.

Before installing the native `file_server_2`, `code_server`,
`global_name_server`, or `net_kernel` host, the CLI checks the rooted
`ProcessServices` name registry. Occupancy alone decides the no-collide rule;
the composition layer neither borrows resident storage nor treats the lookup
as a liveness proof. Scripted named startup retains its configured node and
EPMD lease without publishing a listener. The actual registered `net_kernel`
child's original startup claim consumes that listen operation, then the same
boot progress hook services inbound connections. EPMD discovery therefore
does not spend a peer's setup deadline waiting for that child to exist. The
listener still finalizes the shared node identity and creation before the pg
host is installed. Master launches retain their early outbound connection;
their inbound acceptance waits for actual `net_kernel` registration. Named
noninteractive lazy launches retain their root query host and publish before
application startup, including mandatory-peer synchronization. A custom script
without kernel startup gets that host and publishes its listener after the
script completes. No second surrogate claims a supervised child's name.

`--epmd-mode auto` uses an external EPMD when one answers and otherwise starts
the embedded host at the configured address. `embedded` requires the in-process
host, while `external` requires a separately managed EPMD. `ERL_DIST_PORT`
bypasses EPMD. The CLI chooses the policy; `dreamvm-node::EpmdLease` owns the
resulting service lifecycle without depending on Clap or process-global state.
Both the configured-node and on-demand paths call
`DreamNode::drive_scheduler_once` for ordered scheduler queue drains, peer
polling, backpressure events, and BEAM-visible node-state updates. Both paths
hold the node, listener task, and EPMD lease in `DistributionRuntime`, which
owns the listener-before-drain and peers-before-EPMD shutdown order. Graceful
signal shutdown closes external admission before hooks and resident drain,
but explicitly seals the term domain only after accepted cleanup and the
final distribution worker drain. A deadline still bounds application cleanup.
Selected init-stop and immediate or forced halt retain their existing shared
halt seals. Their final observable halt uses the node's terminal worker drain,
which retires original sources and completes retained receipts through the
existing control and fence consumers without further process dispatch.
The CLI still supplies the surrounding scheduler batches, reconnect cadence, and
process shutdown policy. Immediately before polling, the node step sizes a
quiet-peer read from runnable work, pollable traps, retained outbound heads,
and the nearest scheduler timer. A retained head also keeps the CLI on its
bounded busy cadence while its caller is parked, so each encoding or receipt
phase can reach the next driver turn without an idle delay.
The CLI rechecks canonical scheduler readiness after that drive too. An empty
process batch can still retain native callback or terminal work that needs
another bounded scheduler turn. Unnamed primary and sibling workers, including
dynamic distribution siblings, use that same readiness predicate to select a
short busy park or the ordinary idle cap.
Its seed and dropped-peer sweeps exclude peers held by the VM's
distributed-spawn cleanup fence, so a new connection incarnation cannot arrive
before scheduler-owned node-down cleanup finishes.

### On-demand distribution

A VM started without `-name` or `-sname` can become distributed when BEAM code
calls `net_kernel:start/1,2`. Loaded OTP wrappers and the actual `kernel_sup`
and `net_sup` own live application environment validation, supervisor startup
errors and the public supervisor PID. The concrete native net-kernel child
uses the existing compiled-child plan. Its initialization queues transport
acquisition on the original VM distribution queue, retaining the admitted
child generation and shared producer lifecycle.

The boot executor drains that queue through the existing idle hook. The CLI
qualifies the name, resolves the cookie, acquires EPMD and listener resources,
then publishes identity and activates scheduler workers. It returns readiness
to the original child, not directly to the public caller. No second root host
or replacement supervisor is created. The actual supervisor releases its
public startup result only after the child completes original ready admission.

The child's already-normalized tick time and intensity reach both listening
and dialing options. Its original claim applies the selected values before
inbound service; an early master connection receives the same update, and
every later completed handshake receives the current configuration before
pool publication. Listener construction options do not remain a second
wire-tick authority. Live ticktime changes retain the selected divisor. Both
the configured serve wait and the on-demand scheduler's bounded parks use the
current periodic or transition deadline, retaining their original shutdown,
listener, scheduler and I/O wake arms. A completed peer poll does not pay an
additional interval or fixed backstop before its next eligible tick.

Ordinary `net_kernel:stop/0` follows the loaded supervisor terminate/delete
path. The child first stops its original drive and reply producers, then asks
the existing transport owner to retire the incarnation. The CLI joins the same
producer fence but never terminates or awaits that already-closing child.
Its reply releases the child watcher and original deferred close. Final halt
also fences producers and closes the existing stop queue after transport
teardown, settling admitted and late stop waits without a circular join.
For an initial scripted `-name` or `-sname` launch, the registered `net_sup`
child claims the retained configured transport through the original startup
queue before it is advertised. It retains static stop classification; a bare
launch without an OTP supervisor keeps the existing root host. Public init
name flags remain visible, so OTP resolver initialization follows the selected
name mode. The child's same-PID `auth:sync_cookie/0` completes before startup
readiness.

The node name and creation enter the shared VM identity domain as one atomic
snapshot. Publication and worker activation keep the same existing fatal
failure boundary once a live identity has become visible. The child checks its
original cancellation and generation before transport acquisition and never
publishes ready after cancellation. Custom registrar transport callbacks run under their pinned OTP identities:
`start_link/0` is supervised by `net_sup`, while `listen_port_please/2` and
`register_node/3` run under the admitted native `net_kernel` child mailbox context.

An unnamed multi-scheduler VM creates dormant distribution endpoints during
assembly. They own no peer, listener, or EPMD resources until
`net_kernel:start/1,2`. A dormant sibling reads only the shared owner phase; it
does not touch the endpoint channel, host-operation sender, or external ingress
as part of that distribution-owner gate. Ordinary scheduler work continues.
Once active, each endpoint publishes through a nonblocking 64-entry FIFO and
retains at most one unsent batch under backpressure. It runs no ordinary
scheduler slot until that batch is admitted.

Bridge construction and dynamic-runtime binding likewise inspect only the
scheduler set's non-latching VM scope. The primary bounded ingress used for the
quiescence fence is acquired only after `net_kernel:start/1,2` begins worker
activation. While polling activation, the primary drains worker FIFO capacity
as needed but runs no BEAM slot before every sibling acknowledges.

The primary checks active worker work every 64 scheduler slots and drains at
most 64 batches per check. It always attempts one primary slot before another
worker drain. Listener and peer-pool service run once per outer drive pass; an
idle primary ends its slot batch so the next outer pass services them again.
Shutdown first stops listener admission, then quiesces the workers through the
VM-wide fence. While waiting, the primary drains capacity for any retained
final batch, runs a primary slot between drains, and performs the final
unbounded worker drain. Once no ordinary slot can run, the primary performs
one final old-incarnation network drive across every outbound operation class.
It then finalizes unpublished distributed spawns from the node, primary and
quiesced worker cohort before disconnect and reset. Exact-reference failure
events reach the original scheduler homes; no new frame advances during this
finalization, and installed frames retain connection-owned teardown.
`net_kernel:stop/0` uses the original supervisor child shutdown. The native
child fences its drive and pending connect-reply tasks before requesting
transport retirement. The transport owner fans node-down through every
scheduler, clears residual outbound and other old-incarnation work, consumes
the lifecycle authority to reset the shared `VmIdentityDomain`, releases EPMD,
and returns the worker owner to `Dormant`. Its reply lets the original child
complete its generation-bound terminal and release the waiting supervisor.
Internal identities follow that atomic node-and-creation lifecycle; they are
not rewritten during start or stop. The original OTP supervisor returns `ok`
after child retirement; a later start creates a fresh runtime and child. A statically named live node
returns `{error, not_allowed}`, while a dormant owner returns
`{error, not_found}`. At `+S 1:1` no worker bridge exists; the primary performs
the same lifecycle directly. Static configured boot, embedded named boot, and
on-demand boot all inject the scheduler set's identity domain into
`DreamNode`; no CLI-side publication step can race the node coordinator's
listener commit.

Listener shutdown is the stop transaction's irreversible commit point. A
later bridge or ownership failure fails the VM closed rather than resuming
BEAM code with a partial identity. Final process shutdown uses the same
quiescence and drain but returns workers to `Terminal`, not `Dormant`. The
shared VM identity becomes terminal only when the final scheduler owner is
released. Retained identity projections keep the last complete snapshot, but
cannot reactivate distribution.

Locally minted identities belong to the VM that created them; they are not
classified as local by comparing node-name text. A new VM starts
non-distributed as `nonode@nohost`. When distribution starts, `DreamNode`
publishes the complete registered node name and creation as one VM-wide
snapshot. Existing and newly minted local pids, ports, and references then
report that live identity through `node/1`, ETF serialization, and
distribution without being rebuilt or losing their source-VM ownership. See
the
[on-demand distribution differential](../../crates/dreamvm-cli/tests/dream_net_kernel_start_diff.rs).

The daemon and cluster probes create their Tokio runtimes at the application
edge. Foundation and runtime crates remain independent of that executor
choice. A BIF body must never block one of these scheduler threads with
`Handle::block_on`; genuine asynchronous work traps back to the scheduler as
described in [Resilience](../stewardship/resilience.md).

### Erlang and Elixir tool launchers

The executable is a multi-call binary. `dreamvm link` creates command entries
for:

- `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, and `typer`; and
- `elixir`, `elixirc`, `iex`, and `mix`.

Invocation through one of those basenames bypasses normal Clap subcommand
parsing and enters the matching compatibility launcher. The shared basename
set in `dreamvm-host-runtime`, the dispatch match in `src/lib.rs`, help routing,
and tests must change together.

The executable also answers to its own name as an emulator. OTP starts a child
node by resolving `init:get_argument(progname)` on `PATH` and running it with
emulator flags, which `peer:exec/1` and `slave:mk_cmd/5` both do, so the
launcher's own basename joins the compatibility entries on the BEAM-owned
`PATH` and an argument list that leads with a `-` or `+` flag enters the `erl`
launcher rather than Clap. Both sigils are required: `erlexec.c`'s argument
switch reads `-` as the init and user flags and `+` as the emulator's own, and
an unnamed `peer:start/1` puts the caller's `args` first, so a `+` flag can lead
the child's command line. Subcommands are bare words, so only `--help`,
`-h`, `--version`, and `-V` remain the launcher's own; every other leading
flag of either sigil belongs to the emulator. A leading bare word stays a
subcommand; that is the one place the two grammars overlap, and no upstream
re-exec produces such an argv. A marker-flag whitelist does not work here,
because the upstream callers do not agree on one: `peer` appends `-user peer`
and `slave` emits no `-user` flag at all.

The launchers execute the corresponding OTP or Elixir modules on DREAM; they
do not delegate to a separately installed BEAM runtime. Accepted flags must be
honored or rejected clearly. They must not be silently accepted and discarded.
Compatibility tests compare help, version output, exit status, and stream
selection with the pinned tools where those are part of the upstream contract.
Erlang startup actions preserve OTP's argument types: `-s` converts extra
arguments to atoms, while `-run` and terminal `-S` pass strings as Erlang
charlists.

On Unix, the public entries are relative symbolic links to the executable. On
other platforms they use the platform executable suffix and contain the same
multi-call program, using hard links where possible and copies otherwise.
Regular entries created by DREAM carry content-based ownership records. This
lets `--force` replace a stale DREAM entry while refusing an unrelated file.
An exact copy of the current executable can acquire a missing record; a stale
entry cannot. Mismatched records are refused. Replacement first moves the old
entry and record into same-directory recovery storage. If a concurrent change
prevents rollback, the diagnostic names the recovery directory instead of
overwriting the new file.

`dreamvm link --release-root REL` targets an assembled release's own bundled
ERTS instead of a plain directory. A release built with bundled ERTS bakes an
absolute `ERTS_BIN="$SCRIPT_PATH"/../../erts-<vsn>/bin/` into every generated
script, so leading `PATH` with DREAM never reaches it. The overlay replaces
what lives in that one directory: `releases/start_erl.data` names the ERTS
version, each DREAM-implemented program there is renamed to
`<name>.erts-displaced`, and a DREAM entry takes its place. Only the programs
that ERTS itself shipped are taken over, so the release does not gain `mix` or
`iex` entries it never had. The generated scripts stay byte-identical, which a
rewrite of those scripts would not: the release tool regenerates them on every
build. `--revert` restores the displaced programs and removes the DREAM
entries; `--list` reports both directions without touching the tree. A release
with no `erts-<vsn>/bin` is refused with the reason, because leading `PATH`
already reaches that shape. The differential builds a real bundled release and
runs the same unmodified `bin/<app>` script on its C ERTS, on DREAM through the
overlay, and on C ERTS again after `--revert`.

CLI-started VMs put these entry points on their BEAM-owned `PATH`. In inherited
mode, an installed tree can reuse its adjacent entries. A standalone
application binary uses a private temporary command directory for the VM
lifetime. This lets `System.cmd("mix", ...)`, Mix subprocess tasks, and
dependencies find the same embedded application binary without requiring a
system BEAM installation.

The generated-application acceptance test also covers `mix cmd` and a function
alias using `Mix.shell().cmd({program, args})` with no host tools on `PATH`.
`mix cmd --shell` takes a different route through `System.shell`; it works when
the application supplies an OS shell, while the nested bare `mix` still
resolves to the generated binary. DREAM does not add a shell to the private
tool directory.

A custom Rust executable can opt into the same behavior. It configures its VM
with `ChildCommandPolicy::current_executable()` and calls
`dispatch_compat_tool_with_bundle()` before parsing its ordinary arguments.
Additional basenames may point to that executable, but their dispatch remains
application code. This is intentional: DREAM can implement its compatibility
commands, while an application decides what its own `rebar3`, console, or
administrative entry point means.

`--beam-env empty` inherits no host variables. It creates a private `PATH`
containing only this executable's compatibility entry points. Both modes create
a writable private `HOME` for tools such as Mix when the selected environment
has no `HOME`; an inherited or explicitly supplied value is left unchanged.
Values supplied with `--beam-env-set` take precedence, and an explicit `PATH`
follows DREAM's private tool directory. This keeps nested language tools
available without accidentally exposing the host's programs or user-level
package caches.

Before BEAM execution, CLI startup retains the selected OTP installation root
with the original init script metadata. Explicit `-root <dir>` command-line flags
(passed via `--otp-root`, or `-root` in `erl_flags`, `loaded_vm_args`, or
`init_args`) take precedence over `DREAM_OTP_ROOT` (and `DREAM_ROOT`), matching
stock `erl -root <dir>` semantics. `code:root_dir/0`, `code:lib_dir/0`, and the
init root argument keep that identity when code paths change. When an embedded OTP
archive is selected, it materializes to disk into a deterministic, process-cached
directory (`$TEMP/dreamvm-otp-<prefix>` with a `.complete` marker file).
`code:root_dir/0` reports this physical directory containing `lib/` and `releases/`,
providing a genuine on-disk installation tree for `file:list_dir/1`,
`file:read_file_info/1`, and `mix release` with `include_erts`.

Custom-user selection follows `user_sup`'s ordered shell-control flags. Once
the original kernel supervisor has completed startup, its `user_sup` owns the
selected module's `start/0`; the CLI does not apply it again. Bare launches
retain their fallback, and the explicitly deferred peer retains its original
postboot apply. The real boot controls in `dream_boot_contracts_diff` compare
root readback and the actual custom-user start log with pinned OTP.

The `erl` compatibility launcher also accepts OTP's `-env NAME VALUE` form.
Like `--beam-env-set`, it updates the VM-owned environment without mutating the
host process environment; options after `-extra` remain application arguments.
Before classifying flags, both the `erl` compatibility entry and `dreamvm erl`
merge the documented erlexec sources in OTP order: `ERL_AFLAGS`, the explicit
command line, `ERL_FLAGS`, then `ERL_ZFLAGS`. Source separators keep a trailing
flag from borrowing a value from the next source. `-args_file` works in any
source, including nested files. Relative include names use the launcher process
working directory, including when they appear in a nested file. Every source's
`-extra` tail joins the final plain-argument list in encounter order. When both
`-sname` and `-name` are present, `-sname` selects both the node value and
short-hostname qualification regardless of source order, matching OTP;
repeated flags of the selected form use their first value. Native distribution
withholds the selected flag from OTP's boot supervisor but retains the resolved
typed mode separately, so `net_kernel:longnames/0` still returns `true` for a
long name and `false` for a short name. A selected mode the name cannot run
under is refused before the node is built, reproducing
`net_kernel:create_hostpart/2`: a dotted host under short names exits 1 with
`Can't set short node name!`. A bare name is qualified from the same OTP
function's other clauses: the short arm appends the hostname, and the long arm
appends the hostname AND the resolver's domain, refusing with `Can't set long
node name!` when there is no domain to append. The hostname and domain come
from `dreamvm_bif_inet::resolver_identity`, which replicates `inet_config`'s
own derivation (the hostname split, a `domain` line in `resolv.conf` where a
`search` line supplies nothing, then the Linux canonical-name recovery),
honouring `ERL_INET_ETC_DIR` the way `inet_config` does. Only an explicit
command-line `-S` is terminal; the same token in an environment source or args
file remains an init flag because erlexec places a separator after it. Known
unsupported options in an environment source go through the same loud
compatibility check as command-line options.
`-connect_all false` remains an init argument. OTP's `global:init/1` consumes
that argument, writes `kernel.connect_all = false`, and disables its automatic
full-mesh connection policy.
The launcher accepts the `-emu_type TYPE -emu_flavor smp` selection for the
current executable and consumes both flags before `init:get_arguments/0`.
`TYPE` is `debug` when Rust assertions are compiled in and `opt` otherwise,
matching `erlang:system_info(emu_type)`. Omitting the pair selects the current
executable. Requests for a different type, lock-counting build, or flavor fail
clearly and name the available pair instead of being silently ignored.
`-start_epmd true` uses the normal first-node-starts policy, while
`-start_epmd false` requires an external EPMD. This erlexec-only flag is also
consumed before init; an explicit daemon `--epmd-mode` takes precedence.
On Unix, `-epmd COMMAND` replaces the startup step with one shell command. It
runs only when the launcher starts a named node and `-start_epmd` has not been
set to `false`; afterward DREAM requires the external daemon instead of hiding
a failed command behind its embedded EPMD. The command is launcher state and
does not appear in `init:get_arguments/0`. Because `-epmd` is itself a startup
policy, combining it with DREAM's `--epmd-mode` is a usage error.
`-no_epmd` retains erlexec's `-proto_dist PROTOCOL` prerequisite and both flags
remain visible through `init:get_arguments/0`. An unnamed VM starts normally,
without contacting or starting EPMD. Starting distribution later returns
`{error, nodistribution}` instead of silently selecting DREAM's EPMD-backed
native transport. A statically named node or `-remsh` still needs an alternative
carrier, which DREAM does not currently provide, so that combination fails
clearly at the launcher boundary.

On Unix, the Elixir and IEx launchers accept
`--pipe-to PIPEDIR LOGDIR`. The launcher returns after a detached supervisor
has created an OTP-compatible FIFO pair, the first rotating `erlang.log.N`
file, a PTY, and the VM child. Pipe clients negotiate the standard version-1
session handshake; terminal input, window-size updates, live output, logging,
and child shutdown then remain owned by the supervisor. Output logs default to
five generations and 100,000 bytes per generation;
`RUN_ERL_LOG_GENERATIONS` (2 through 1,000) and `RUN_ERL_LOG_MAXSIZE` (1,000
through 1,073,741,824 bytes) override those bounds. The rotating log is also
timestamped exactly as `run_erl` timestamps it: every `LOGGING STARTED` banner
carries the formatted instant, an `ALIVE` line is written after the log sits
idle for `RUN_ERL_LOG_ALIVE_MINUTES` (default 15), and a plain timestamp marks
traffic that resumes after `RUN_ERL_LOG_ACTIVITY_MINUTES` (default 5, or
`alive/3` when only the alive value is set) of idleness.
`RUN_ERL_LOG_ALIVE_FORMAT` (a `strftime` string, default `%a %b %e %T %Z %Y`)
and `RUN_ERL_LOG_ALIVE_IN_UTC` (set and not `0` selects `gmtime`) shape that
timestamp; DREAM renders it through the same libc `strftime` `run_erl` uses, so
the `%Z` zone abbreviation matches on the host. Setting `RUN_ERL_DISABLE_FLOWCNTRL`
(to any value) clears `IXON`/`IXOFF` on the VM's controlling terminal so
`Ctrl-S`/`Ctrl-Q` reach the application instead of pausing the tty, exactly as
`run_erl` does. The FIFO pair is removed
when the VM exits, and that exit is the supervised child's own: the supervisor
flushes the output already waiting on the PTY rather than waiting for the
master to report end-of-file. A master reports end-of-file only once the last
slave descriptor closes, so a process the command left running keeps the PTY
open indefinitely and waiting on it would park the supervisor on a VM that has
already gone. This path re-executes the same assembled application binary
and does not look for host `elixir`, `iex`, or `run_erl` programs. Other
platforms reject the option rather than pretending to detach.

The Unix compatibility directory also exposes standalone `run_erl` and
`to_erl` entries. `run_erl` accepts its whole command grammar,
`run_erl [-daemon] (pipe_name|pipe_dir/) log_dir COMMAND [parameters ...]`,
and executes the command through `/bin/sh -c`, matching OTP's command-string
boundary; further operands become that shell's positional parameters. The two
dimensions are independent:

- `-daemon` detaches and returns as soon as the FIFO pair, log, PTY, and child
  exist. Without it `run_erl` stays in the foreground and the caller blocks
  until the supervised program is gone, then reports
  `Erlang closed the connection.` and exits 1, the status OTP's `run_erl`
  produces on a platform whose PTY master reports `EIO` after the last slave
  closes.
- A first operand ending in `/` names a directory, in which the next free
  `erlang.pipe.<N>` pair is created. Any other first operand is an explicit
  pipe base name used verbatim as `<base>.r` and `<base>.w`. An explicit name
  has no next number to move to, so a second `run_erl` on a pipe another one
  already owns prints `Erlang already running on pipe <base>.` and exits 1
  without touching the rotating log.

`to_erl` accepts an explicit FIFO basename or a directory, selects the highest
numbered pipe, negotiates protocol version 1, uses OTP's terminal mode,
forwards the initial terminal size and later resizes, translates SIGINT to the
break path, restores the terminal on detach, forwards byte streams, and
detaches on Ctrl-D. The generated Mix release `daemon` command, a real-PTY
lifecycle test, a pinned OTP/DREAM standalone round trip, and a grammar
differential that runs every `-daemon`/pipe-form combination on both
implementations cover these entries.

On Unix the compatibility directory also carries `heart`, the watchdog OTP's
`heart.erl` starts when a node is given `-heart`. `heart.erl` runs
`open_port({spawn, "heart -pid <ospid> [-ht Seconds]"}, [{packet, 2}])` and
beats it every few seconds; if the beats stop, the watchdog kills whatever is
left of the VM and executes `HEART_COMMAND`, which conventionally starts the
node again. `HEART_BEAT_TIMEOUT` (11 seconds and above) sets how long a gap is
tolerated, `heart:set_cmd/1` overrides the command for the running node,
`HEART_NO_KILL=TRUE` suppresses the kill, and `HEART_KILL_SIGNAL=SIGABRT`
replaces `SIGKILL`. With no command anywhere the watchdog reports
`Would reboot. Terminating.` and stops rather than pretending to restart
anything.

A deliberate stop must not reboot. The real OTP `init:stop/0,1` wrappers
send their ordered control message to DREAM's registered init relay. The
boot driver records the exact kernel Heart PID in that relay before later
boot directives run. The runtime first runs application shutdown callbacks,
then sends Heart the original init owner's shutdown EXIT and waits for Heart
to finish its `SHUT_DOWN` protocol before publishing the final halt. A later
immediate `erlang:halt` can supersede a pending deliberate stop. All CLI halt
settlement sites reread that same transaction's final published code. If a
sibling has reserved an immediate winner and is still sealing admission, the
CLI waits without driving ordinary process slots; it never returns the
superseded Drain status. `halt/0`,
`init:reboot/0`, a killed VM, and a wedged VM reach the reboot path. The
reboot control is consumed by the same registered relay and application
shutdown path, but sends no Heart `SHUT_DOWN`, preserving watchdog restart.
The watchdog is Unix-only: it reboots by `kill(2)` and `/bin/sh -c`, so elsewhere
`-heart` is withheld with a warning and OTP takes its unconfigured path.

`erl -master MASTER` implements OTP's boot-time file and user relays. It
requires `-name` or `-sname`; DREAM starts the configured native distribution
transport and connects to `MASTER` before the OTP boot script starts
`file_server` and `user_sup`. That same runtime is retained and serviced once
per bounded scheduler slot throughout synchronous boot, then handed to the
ordinary serve loop. The stock OTP processes remain authoritative: the local
`file_server_2` monitors and forwards to the master's remote file server, and
the local `user` relay forwards I/O to the master's registered user process.
On-demand startup uses the original `erl_distribution` and supervisor
bytecode to consume current `kernel.epmd_module` and retain its structured
startup result. Default transport acquisition belongs to their original
native child. The real registrar fixture pins `start_link/0` in `net_sup`
and `register_node/3` in `net_kernel`; on-demand custom startup runs under
those exact identities and matches the pinned OTP reference.

Cookie resolution retains an explicit empty argument through named and
on-demand startup. Only an unseeded VM default falls back to the cookie file.
The literal `nocookie` atom is distinct from both absence and the empty atom;
empty authentication does not bypass the handshake.

Registrar selection and application startup consume the final merged
environment, including file overrides and command-line kernel values.
Both boot-script and synthetic application startup seed synchronization terms
unchanged into `ac_tab`. A bare daemon with an explicit timeout admits the
original kernel application before readiness and deferred distributed apps.
Its `kernel_config` child owns validation, peer discovery, linked timeout
workers and receive waits. Missing timeout keeps the original bypass;
explicit infinity waits for mandatory and optional peers. There is no native
synchronization projection or parallel wait loop.

Configured startup supports ordinary `erl_epmd` discovery and
`ERL_DIST_PORT`. Eager master and bare startup cannot run BEAM registrar
callbacks before the boot executor exists. Deferred ordinary named startup
retains the explicit custom-registrar refusal too: the current node callback
bridge would invoke `start_link/0` again and apply transport callbacks through
isolated callers. It has not been joined to the original `net_sup` registrar
and the admitted kernel child's callback context. That original-child
callback and admission contract remains required; registering the supervised
module alone does not qualify its transport callbacks. Fixed-port bypass
makes those callbacks irrelevant and remains supported.

On Unix, `erl -man [MANOPT...] PAGE` follows erlexec's host-tool contract. It
sets `MANPATH` to the `man/` directory of the DREAM installation and replaces
the launcher process with the operating system's `man` command. The viewer and
its pager therefore own the terminal, streams, signals, and exit status. This
mode does not need a host Erlang executable, but it does need a host `man`
program and a matching manual-page tree on disk. Runtime archives do not claim
to contain host manual files. A standalone binary without that optional tree
gets the same clear missing-viewer or missing-page result as a similarly
minimal OTP installation.

`erl -make` uses the bundled OTP `make` module. It reads the ordinary
`Emakefile` in the current directory, recompiles changed modules, ignores later
launcher arguments as erlexec does, and exits with the build result. The
launcher performs this rewrite before choosing the boot script or shell, so it
does not rely on a host `erl` executable.

`erl -compile FILE...` uses the bundled OTP compiler's batch entry point and
exits with its status. Unlike `-make`, it keeps the following arguments so the
named files reach `c:lc_batch/1`.

Command-line `erl -S MOD [FUN [ARGS...]]` suppresses the shell and treats every
remaining token as part of one terminal call. The selected function always
receives one list of strings, including an empty list when no arguments follow;
tokens such as `--` and `-option` are values rather than new VM flags.

On Unix, `-configfd FD [FD ...]` consumes inherited configuration descriptors.
The launcher accepts the optional `.config` suffix, reads each descriptor to
EOF with OTP's 128 MiB bound, closes it, resolves string includes relative to
the active boot script, and caches the parsed root term for restart. File and
descriptor sources merge in their original command-line order. Non-Unix builds
reject the flag explicitly until they have an equivalent descriptor-ownership
API.

The private path contains DREAM's compatibility entry points, not arbitrary
host programs. Mix aliases that call tools such as `git`, `make`, or a custom
port executable retain those runtime dependencies unless the application
packages the tools itself. Build-only commands belong in the producer phase.

### Application assembly

`dreamvm build` is an orchestrator, not a replacement for Cargo, Mix, rebar3,
or Gleam. It reads `dream.build.toml`, invokes the selected build tools, checks
their lockfiles and output layout, packages complete OTP applications, emits a
small Rust binary crate, and asks Cargo to build it.

The application ZIP encoder is shared with Rust-owned Cargo build scripts
through `dreamvm-build`. This crate adds manifest ordering, runtime-profile
closure, aggregate limits, producer execution, provenance, and generated
executable composition around that packer.

Ordinary assembly passes no application modules to the static artifact
materializer. It emits an empty executable catalog and runs bundled bytecode
through the selected interpreter. Generated startup carries runtime identity
metadata but no linked application entry addresses or legacy native fallback.

The retained internal artifact encoder and its unit tests cover static object,
manifest, provenance, and link-plan construction. Earlier generated-project
certification exercised retained native entries, reduction charging, and
observability fallback. That evidence describes the retired execution path;
it does not establish native execution in the current generated product.
A later native-entry authority cutover must supply its own production and
pinned C BEAM evidence before generated execution can be enabled.

Non-ejected builds use a self-cleaning workspace under
`$XDG_CACHE_HOME/dreamvm/build` or `$HOME/.cache/dreamvm/build`; they never
silently place the generated Cargo target in the system temporary directory.
`--scratch-dir` overrides `DREAM_BUILD_SCRATCH_DIR`, which overrides that
default. Scratch placement is build-host policy and is not a manifest field.
Ejected workspaces are synchronized in place: byte-identical Cargo inputs keep
their metadata, changed generated files are updated, and stale bundled source
or application files are removed. This is what lets Cargo reuse an ejected
workspace's release artifacts across assembly runs.

An unlocked build creates or refreshes `dream.build.lock`, the generated
Cargo dependency lock beside the manifest. `--locked` requires that file and
passes Cargo's lock enforcement through dependency resolution and the release
build. Use it for CI and release assembly after reviewing an unlocked lockfile
update. It does not claim that BEAM package caches or producer commands are
offline.

The chosen Rust target and any explicitly selected producer-tool overrides are
build-host requirements. Omitted Mix tools route through the current DREAM
executable. Omitted rebar3 and Gleam tools use the versions pinned in
`mise.toml`. On first use, DREAM imports a matching executable from the
build-host `PATH` or downloads a checked official release. Remote archives are
bounded and their pinned SHA-256 is verified before extraction. DREAM stores
the executable in a persistent content-addressed cache and records the digest
under the pinned version and host platform. Later builds verify and reuse that
object even if the original installation and network are unavailable.
`DREAM_BUILD_TOOL_CACHE` selects a non-default cache; otherwise DREAM uses the
user's XDG or HOME cache directory. These producer tools are build inputs, not
runtime requirements of the resulting executable. External producers receive a
private `PATH` prefix for this executable's standard Erlang and Elixir commands,
so rebar3's escript interpreter and Gleam's compiler subprocesses do not require
a second host OTP installation. The inherited build-host `PATH` follows that
prefix for Git, native compilers, project scripts, and other external tools.
Explicit bare producer tools are resolved against that original host path
before the private prefix is added, so a requested host `mix` is not shadowed
by DREAM's recursive `mix` entry.
Each Mix producer receives
private absolute `MIX_BUILD_PATH` and `MIX_DEPS_PATH` directories in the build
workspace; project-local `_build` and `deps` trees are ignored.
`--package-cache` or `DREAM_BUILD_PACKAGE_CACHE` supplies one persistent
package-object root without changing artifact identity: Mix receives a private
`HEX_HOME`, rebar3 receives `REBAR_CACHE_DIR`, and Gleam receives the root as
`XDG_CACHE_HOME`. No setting leaves each producer's normal user cache in place.
The cache placement does not disable network access, copy credentials, or
control arbitrary producer hooks. Already-built OTP application trees can be
embedded directly.
Assembly recursively carries the regular files below each application's `ebin`
and optional `priv` tree; it does not sweep in other source-tree directories.
Bundled resources support whole-file reads, read-only opens, directory
enumeration, and stat queries through the ordinary `file` and `prim_file`
interfaces. Stat results carry exact archive size, type, and mode without
inventing host timestamps or identity. Loose `ebin` paths remain ahead of
bundle paths for development and release layouts where filesystem-based code
loading and reload workflows are preferable. A checked rebar3 workflow invokes
the external rebar3 archive through the assembled executable's `escript`, then
places the resulting loose `ebin` ahead of the bundle. Its compiler and runtime
proof runs with an empty host `PATH`; plugins and hooks that call unrelated
programs remain host-tool requirements. The checked Gleam workflow creates the
assembled executable's compatibility entries, invokes the external native
compiler with only those entries on `PATH`, and loads two changed shipments
ahead of the bundle. Gleam's package cache, network access, credentials, and
project-specific external tools remain build-host inputs. The locked Gleam
producer fixture includes a path dependency, `gleam_stdlib`, `gleam_erlang`,
`gleam_otp`, and application `priv` data. Its exported shipment runs stdlib
list transformations and Unicode string FFI under both DREAM and pinned OTP.
A real static supervisor starts and restarts a counter actor, with original
and replacement PID/state checks, selective subject and monitor receives,
and normal supervisor stop plus child shutdown. The package lock stays
byte-identical through export. These scenarios do not establish complete
package API coverage.

Each producer command has a 30-minute default deadline. A `beam_projects`
entry can set `timeout_seconds` for slower or deliberately shorter builds.
Standard output and standard error are drained concurrently into independent
1 MiB head-and-tail captures. Failures and timeouts include both streams and
name any omitted byte count. Timeout cleanup stops the command before assembly
returns; on Unix the command runs in a separate process group so its compiler
and helper descendants are stopped with it.

## Invariants and failure behavior

- Final distribution teardown must admit every peer's link and monitor
  effects before resetting the network incarnation. A rejected teardown
  fails closed through the same terminal shutdown as a rejected final drain.
- The package is named `dreamvm-cli`; the shipped executable is named
  `dreamvm`.
- The stock executable links no application-specific native crate and carries
  no generated application payload.
- Generated executables use the same CLI library and an explicit immutable
  runtime bundle. They do not fork the command implementation.
- Runtime archives and application bundles are validated before installation.
  Invalid paths, identities, layouts, duplicates, or limits are typed errors,
  not partial installations.
- CLI, environment, file, and default precedence is defined in
  `dreamvm-config`. The daemon adds only the OTP compatibility fallback that
  requires its already-parsed `sys.config`: `kernel.logger_level` sits below
  DREAM's explicit logging sources and above the built-in default.
- Compatibility entries preserve executable-basename dispatch. Unix links are
  relative. On other platforms, `link --force` replaces only regular entries
  whose DREAM ownership record still matches their contents. Unowned files are
  never overwritten.
- User input, configuration, bytecode, network failures, and build-tool
  failures produce diagnostics and nonzero exit status. Panics are reserved
  for internal invariants.
- BEAM producer commands have a finite deadline and bounded diagnostic capture.
  Timeout cleanup completes before the producer error is returned.
- Mix producer application graphs come only from DREAM-owned build and
  dependency paths. The pinned rebar3 and Gleam executable cache does not
  capture package-manager homes, external programs, or network inputs.
- Locked assembly never creates or updates `dream.build.lock`; Cargo must
  accept the committed dependency graph unchanged.
- Generated native binaries require unwinding. Assembly rejects
  `panic = "abort"` because synchronous native panic isolation depends on
  `catch_unwind`.
- Runtime payloads and the unreachable P3 native-text store are per VM. The
  allocator, current legacy native code, JIT registration, and other
  process-wide host facilities are still shared by VMs in one OS process.
  This crate is not a hostile-tenant sandbox boundary.

## Cargo features

The default executable uses the safe process heap and interpreter, jemalloc,
embedded OTP, embedded Elixir, and the source bundle needed by `dreamvm build`.

The composition features are:

- `embedded-otp` and `embedded-elixir`, which package runtime module trees;
- `embedded-source`, which packages the unpublished DREAM and erly sources
  needed to generate portable assembly projects;
- `unsafe-jit`, the optional Cranelift JIT wiring in its owning crates;
  it does not enable generated application native entries;
- `test-observability`, which forwards maintainer-only scheduler, process,
  collection, running-process root composition, map-update and explicit
  code-service counters plus
  deterministic non-distributed daemon output;
- `alloc-jemalloc` and `alloc-mimalloc`, which are mutually exclusive global
  allocator choices; and
- `oom-hook`, an off-by-default hook that still requires Rust's unstable
  allocation-error API.

`#![forbid(unsafe_code)]` applies to the CLI crate itself. Unsafe runtime
features remain isolated in their owning crates under the repository's feature
gate and evidence rules.

The CLI names the facade with `default-features = false` and requests its
ordinary selected runtime composition. The executable uses one process heap
and root authority and does not execute the retired owning-term native
product. No migration or arena feature selects an alternate runtime.

Application-specific builds should select a runtime profile through
`dream.build.toml` rather than manually reconstructing the generated Cargo
feature set.

## Tests

Tests are grouped by the boundary they protect:

- unit tests cover parsers, launch-prefix assembly, basename dispatch, project
  generation, lints, release discovery, health probes, and lifecycle helpers;
- CLI integration tests cover help, output streams, exit status, compatibility
  entry behavior, generated native projects, builds, real `.beam` execution,
  and real OTP-text crashdump-to-JSON rendering;
- artifact construction tests cover the retained internal static encoder;
  generated application execution uses the selected interpreter, while prior
  retained native execution evidence belongs to the retired path;
- differential tests compare language tools and runtime behavior with the
  pinned OTP and Elixir versions. The modern socket TCP differential also
  observes that an accepted child inherits the listener's OTP receive-buffer
  setting;
- the live `eldap` differential drives the real OTP client bytecode through a
  local bind, multi-response search, and asynchronous close under both pinned
  OTP and DREAM. Its external timeout retains protocol progress and any boot
  executor scheduler snapshot emitted on failure; this exact session passes
  without supporting the former unproven claim that any second synchronous
  network operation wedges the escript path;
- daemon and acceptance tests exercise PTYs, signals, EPMD, distribution,
  application boot, release layouts, and mixed Rust/BEAM executables; and
- the supervised-counter, Erlang interop, and Gleam interop examples verify
  assembled executables from clean runtime directories.

Use the repository entry points rather than inventing a narrower substitute:

```sh
cargo test -p dreamvm-cli --lib
cargo nextest run -p dreamvm-cli
just compat-cli
just supervised-counter
just erlang-interop
just gleam-interop
just gate
just preflight
```

Many external-tool and daemon differentials are intentionally ignored in the
ordinary package run and are driven serially by their dedicated recipes or the
acceptance suite. Do not remove an ignored test merely because normal nextest
does not execute it.

## Maintainer references

- [Command-line guide](../reference/dreamvm-cli.md)
- [Installing DREAM](../guides/install.md)
- [`dream.toml` schema](../reference/dream-toml-schema.md)
- [Deployment guide](../reference/operations/deployment.md)
- [Mix release guide](../reference/operations/mix-releases.md)
- [VM tuning guide](../reference/operations/vm-tuning.md)
- [Operator observability](../reference/operations/observability.md)
- [Diagnostic runbook](../reference/operations/diagnostics.md)
- [Mixed-language assembly](../reference/rust-sdk/assembly.md)
- [Native Rust lints](../reference/native-lints.md)
- [Known limitations](../reference/known-limitations.md)
- [Durable backlog](../process/backlog.md)

## Non-goals

- Defining VM semantics or serving as the Rust embedding facade.
- Reimplementing language compilers, package managers, or dependency
  resolution.
- Treating embedded runtime archives as the only development workflow; disk
  code paths and release trees remain supported.
- Providing process or hostile-tenant isolation for multiple VMs in one
  executable.
- Carrying speculative commands or unfinished designs. User-visible gaps
  belong in [Known limitations](../reference/known-limitations.md), and durable unfinished
  work belongs in the [backlog](../process/backlog.md).

Both on-demand distribution drive loops answer a duplicate start with the PID
retained by the existing distribution owner, including concurrent requests
that passed the interpreter's registered-name check. This is the original
installed supervisor, not a replacement identity or another registry. OTP's
`erl_distribution:start/1` delegates to `supervisor:start_child/2`, whose
already-running child branch returns that child's existing PID.
