# What works end-to-end today

DREAM runs committed BEAM bytecode, boots OTP and Elixir applications, and
serves a Phoenix application through its selected process heap and root
authority. Its compatibility checks compare behavior with the OTP release
pinned in `mise.toml`. The Rust SDK also supports native-only process homes
and selected term ownership. The paths below identify the runnable evidence.

## BEAM applications

- **Phoenix over HTTP, HTTPS, and distribution.** The
  [acceptance application](../../acceptance/phoenix_app/) uses BEAM processes.
  `phoenix_features`, `http2`, `channels`, `liveview_wire`, `cluster`, and
  `mnesia_dist` exercise endpoints, LiveView wire behavior, PubSub, Presence,
  and distributed state. The [acceptance guide](rust-sdk/acceptance.md) gives
  the current commands and coverage.
- **Phoenix development reload.** `phoenix_code_reload` changes an Elixir
  module and resource through the assembled executable's Mix and verifies that
  the next HTTP request serves the new content.
- **A Mix release.** `dream_mix_release_embedded_boot` boots a real release on
  DREAM and compares its boot output with C BEAM. The suite also runs the
  generated release scripts through DREAM's compatibility commands.
- **Distribution and supervision.** The acceptance suite covers node loss,
  partition healing, `global`, `mnesia`, remote monitors, and distributed
  application placement with real daemon processes.
- **Suspended-process inspection.** With `+D`, a suspended process reports
  its live registers and frames where it stopped, as OTP does. The
  [observability guide](../guides/observability.md) explains the surface.
- **Committed `.beam` files.** The `dreamvm run` command executes a loaded
  module, while differential tests in `crates/dreamvm-cli/tests/` compare
  inets, DETS, Common Test, EUnit, SSH, SFTP, and other OTP behavior with the
  pinned C BEAM. The [compatibility matrix](beam-compat-matrix.md) records
  the per-module status.

To check whether the current process still holds a frame in a module's old
code generation, call `erlang:check_process_code(self(), my_service)`. The
module name must be an atom. Synchronous and asynchronous checks inspect the
same retained execution frames; a module with no old generation returns `false`.

The named `erlang:append/2` function has the same list semantics as `++`:
`erlang:append([a, b], [c])` returns `[a, b, c]`. The left operand must be a
proper list; the right operand may be an improper tail. Direct calls, external
funs and dynamic apply retain that named function in an invalid-left error.

## Rust applications and ownership

- **Native-only processes.** [Native counter](../../examples/native-counter),
  [native supervision](../../examples/native-supervision),
  [process homes](../../examples/process-homes), and
  [Tokio host](../../examples/tokio-host) use `dreamvm-native` without a BEAM
  engine. The SDK consumer check verifies that dependency graph.
- **Rust calling BEAM.** [Calling BEAM](../../examples/calling-beam),
  [embedded rules](../../examples/embedded-rules), and
  [embedded Elixir](../../examples/embedded-elixir) show Rust-driven BEAM
  execution. [Interop testing](../../examples/interop-testing) keeps a real
  `.beam` fixture and OTP oracle beside a live Rust service test.
- **Rust LiveView.** The [Tokenboard counter](../../examples/tokenboard/)
  uses typed Rust assigns and enum events with Phoenix-owned socket state.
  Its HTTP and WebSocket consumer compares an independent stock Phoenix view
  with Rust mount, escaped rendering, tracked diffs, named event payloads,
  server-origin updates, push events, and original-channel retirement. See
  [Phoenix and LiveView](../guides/phoenix-liveview.md) for the supported
  flat-template surface and explicit pinned host-Mix setup.
- **Selected term and resource ownership.** `dreamvm-test` runs real `.beam`
  fixtures with selected entry arguments and detached results. The selected
  resource echo fixture checks exact ownership through the NIF codec. The
  [Rust acceptance guide](rust-sdk/acceptance.md#rust-boundary-evidence)
  explains the focused evidence and its scope.

Linked lexical Rust functions and supported Rustler normal/dirty callbacks run
through real wrapper activation and selected ownership. The external consumer
checks exceptions, resource identity, reload rejection, and independent VM
activation; see [Native functions](rust-sdk/native-functions.md).

The [ported-NIF directory](../../examples/ported-nif/) retains a stock OTP
Rustler oracle. It is not a current DREAM assembly example. Runtime-installed
compiled Rust service factories support BEAM callers; see
[Use Erlang and Rust](../guides/erlang-with-rust.md). Bytecode executes with
Tier-1 and Tier-2 Cranelift JIT compilation by default, and `dreamvm build`
supports build-time `.text` AOT compilation (`--codegen aot|aot-only|aot-closed`),
`.rodata` boot snapshots (`--snapshot`), and whole-program `.beam` tree-shaking
(`--shake=modules|deep`); see [CLI reference](dreamvm-cli.md).

## Run the checks

Install the pinned toolchains, prepare the Phoenix fixture, then run the strict
acceptance suite:

```console
mise install
just acceptance-fixtures
just acceptance
```

For a focused Phoenix check:

```console
just acceptance-test phoenix_features
```

For a Rust-only service:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

For a compiled BEAM module:

```console
dreamvm run path/to/module.beam module:function/1 argument
```

DREAM is pre-1.0 and built from source. The
[known limitations](known-limitations.md) and
[OTP parity gaps](otp-parity-gaps.md) name incomplete surfaces. A difference
from pinned OTP behavior is a bug unless it is a documented additive
extension.

## Port lifecycle tracing

Enable future Port lifecycle events before opening a Port:

```erlang
0 = erlang:trace(new_ports, true, [ports, {tracer, self()}]).
```

A traced birth delivers `{trace, Port, open, Owner, DriverAtom}`; closing
it delivers `{trace, Port, closed, Reason}`. `trace_info/2` reports the inherited
flags and tracer. An exact Port accepts `send` tracing, including the raw binary
control reply in `{trace, Port, send, {Port, {control, Binary}}, Receiver}`.
Future SEND defaults, Port RECEIVE and `running_ports` are not yet supported.
The combined `new` target does not accept Port event masks.

## Classic socket metadata

`file:sendfile/2,5` transfers host files over connected classic TCP sockets.
A live TCP listener returns `{error, enotconn}`; it cannot accept a transfer
merely because it shares socket storage with connected Ports. Invalid numeric
ranges are rejected before the transport refusal.

Read a completed classic socket's lifecycle state and counters with
`inet:info/1`:

```erlang
{ok, Listener} = gen_tcp:listen(0, [{active, false}]),
#{states := States} = inet:info(Listener),
[listen, open] = lists:sort(States),
ok = gen_tcp:close(Listener).
```

Connected TCP sockets report `connected` and `open`; UDP sockets report
`open`. Pending accepts report accepting state, including the retained
multiple-accept cohort. The current backend does not report transient
connecting or driver busy states.

For the modern TCP backend, put `{inet_backend, socket}` first in the
options passed to `gen_tcp:listen/2` or `gen_tcp:connect/3,4`. OTP's loaded
wrappers select that backend and route its module socket handles through
`gen_tcp` and `inet`; classic sockets continue to use Port handles. Without
an override, the wrapper uses the kernel's configured `inet_backend`.

Classic Port `gen_udp:recv/2,3` calls use the loaded OTP wrappers and the
socket's current `inet_db` backend. Direct calls, external funs and dynamic
apply preserve that backend selection; native Rust Resource receivers retain
their typed provider.

Setting `line_delimiter` changes line framing, while querying it with
`inet:getopts(Socket, [line_delimiter])` returns `{error, einval}`, as in OTP.
An IPv4 UDP ancillary TOS value must fit in a byte; an out-of-range value
returns `{error, einval}`.

A raw asynchronous TCP accept inherits the listener's current framing and
binary/list mode when acceptance succeeds. The raw child starts passive;
`prim_inet:accept` applies the listener's active setting through its loaded
wrapper.

## Classic descriptor attachment

Attach a connected TCP descriptor without transferring its ownership:

```erlang
{ok, Fd} = prim_inet:getfd(Socket),
{ok, Wrapper} = prim_inet:fdopen(tcp, inet, stream, Fd),
ok = prim_inet:ignorefd(Wrapper, true),
ok = prim_inet:ignorefd(Wrapper, false),
ok = prim_inet:close(Wrapper).
```

Closing the wrapper leaves the donor open. Explicit shutdown still affects
its shared descriptor. `ignorefd/2` gates active and passive reads; repeating
the current setting returns `{error, einval}`.

On a connected TCP Port, repeated FDOPEN retains an already accepted receive
and its timeout. Its original readiness event qualifies a read from the new
descriptor; a later receive uses the replacement directly. Replacing an
originally owned descriptor leaves the overwritten descriptor open, matching
OTP. Its supplied FDOPEN family and type remain visible through GETTYPE.
An opened or listening TCP Port can attach a connected donor, restore its
original descriptor, then connect or listen again through that same Port.
An already selected active reader stays quiet while the current replacement
is unconnected. Restoring a connected descriptor resumes that reader through
its existing readiness selection.

UDP Port FDOPEN also preserves an accepted passive receive and its original
timeout. The original selected event still gates input from the replacement;
a later receive uses the current descriptor. Restoring the original descriptor
preserves the socket endpoint, and closing the wrapper leaves the donor open.

On connected TCP, a successful `prim_inet:setopts/2` packet change in active
mode delivers complete frames from already buffered bytes before returning.
Changing passive input to `once` also settles buffered input first; if it
delivers a frame, `active` already reads back as `false` when the call returns.
An invalid option suffix preserves its accepted prefix without running the
successful callback's buffered-input trigger.

TCP input captures the configured `buffer` size when a new input allocation
begins. Changing that option preserves an ongoing incomplete frame; the next
allocation uses the new size. A positive passive receive length instead limits
how much input that receive reads ahead.

TCP receive statistics count completed packets. An incomplete line stays
uncounted through a receive timeout and descriptor replacement; completing it
counts the whole line once. Packet-length headers contribute to `recv_oct`
even when they are stripped from the returned payload. Active/passive changes
and buffered SETOPTS delivery preserve the same accounting; HTTP counts each
complete parsed line.

A TCP send into an empty driver queue can acknowledge accepted bytes while
physical output is still blocked. Later output waits at the configured busy
watermarks. A busy append with zero send timeout reports `{error, timeout}`;
`port_command/3` with `nosuspend` returns `false` before decoding command data.
A blocked ordinary command survives a trapped exit and retries its original
bytes when output drains. Killing its caller retires the unsent command.

A finite busy-send alarm survives descriptor replacement and a later CONNECT
with an infinite timeout. If it expires while the Port is Connecting, the
original CONNECT reference receives `{error, timeout}`, the wrapper queue is
cleared, and the former send reply stays pending. Borrowed donors remain open.

On a passive borrowed TCP Port, a busy-send timeout with `send_timeout_close`
clears queued output while retaining the same descriptor and connected state.
The same Port accepts a later send, and closing its wrapper leaves the donor
open. With active input, the timeout reply precedes `tcp_closed`. Repeated
active timeout-close callbacks send that closed notice only once on the same
Port. With `exit_on_close` disabled, the borrowed descriptor and connected state
remain usable. With it enabled, the Port exits normally: its connected owner
receives monitor `DOWN` without a linked `EXIT`, while other linked processes
receive the normal exit. The queued tail is discarded and the donor stays open.
A terminal close fixes the connected recipient before publishing its closed
notice. An ownership transfer already waiting at another process cannot
retarget that accepted exit. When the timeout leaves the Port open, ownership
can still transfer.

On a passive owned TCP Port, `send_timeout_close` releases the physical
socket. The peer receives the accepted physical prefix followed by EOF; the
unsent driver tail is discarded. The same Port can then attach a borrowed
connected descriptor through FDOPEN and exchange bytes again. Closing that
wrapper leaves its donor usable. FDOPEN preserves the Port's existing
once-only closed-notice state. Owned active timeout-close uses the same
reply-before-closed ordering. With `exit_on_close` disabled, the original
Port remains reusable after physical EOF; a later borrowed timeout does not
repeat `tcp_closed`. With it enabled, the Port exits normally, unlinks its
connected owner and notifies independently linked observers.

FDOPEN also preserves the original driver's linger disposition. A Port set
to `{linger, {false, 0}}` still flushes its accepted output after attaching a
borrowed donor with kernel `{linger, {true, 0}}`. Reading back the donor's
kernel option does not replace that original close policy. Both donors remain
usable after the wrapper closes.

For queued output on an owned TCP Port, `exit(Port, kill)` discards the
unsent tail. A literal `exit(Port, killed)` lets the accepted output flush.
Both deliver `killed` to linked processes and monitors; the original cause
still determines the physical prefix delivered before peer EOF.

During literal-`killed` flushing, `erlang:ports/0` still lists the same owned TCP
Port and `port_info/1,2` exposes its metadata and queued bytes. New commands
fail. Once accepted output drains, the Port disappears. The peer receives the
complete payload followed by EOF; exit and monitor messages can arrive earlier.

A retained old writable event can complete CONNECT against the current
FDOPEN descriptor. This can report `ok` even when `peername` still reports
`enotconn`, matching OTP. Closing the wrapper discards its remaining queued
bytes when the callback has withdrawn write interest, even if the old event
registration survives. The borrowed donor stays open. A Port `DOWN` is not a
flush acknowledgement.

## Modern socket protocol names

A local stream reports its default protocol through the same name table as
other modern sockets:

```erlang
{ok, S} = socket:open(local, stream, default),
#{protocol := ip} = socket:info(S),
{ok, default} = socket:getopt(S, socket, protocol),
ok = socket:close(S).
```

`socket:supports(protocols)` reports protocol names and aliases known to the
host. A recognized protocol number can still fail to open for a particular
domain, type, kernel configuration or set of process privileges.

## Batched socket receive

`socket:recvmmsg/6` receives up to the requested number of available messages
with each message's payload, source address, controls, and truncation flags.
Its `nowait` handle uses the same socket selection and cancellation protocol
as `socket:recvmsg/5`. The original received batch remains retained until its
result is installed, so a result allocation retry does not receive again.

## Allocation observations

Running-process GC trace events report the same information keys and
collection-kind tags as pinned OTP. Map updates such as `maps:remove/2`
complete across scheduler yields without repeating the call or charging its
entry again. The `recent_size` field in GC traces and
`process_info(Pid, garbage_collection_info)` reports the mature young prefix,
excluding fresh appends. Boxed-integer headers and magnitude limbs, and the
header and payload words of finite floats, are included in the corresponding
young, old and message-buffer quantities.
Installed message-fragment words appear in `mbuf_size` until collection
incorporates them into the contiguous `heap_size`. The stack reading includes
saved continuation words. Remote `process_info/2` replies are built outside the
target heap, so constructing the response does not add words to the target or
trigger its garbage collection.

Repeated boxed integers, finite floats, ordinary references and external
PID, Port or reference values copy independently in nonliteral tuple or cons
graphs with these leaves and immediate values. Generated Port monitor DOWN
messages also copy their qualified reason graphs independently. On-heap fit
uses the complete copied quantity, and GC-info reports their allocated words
in the contiguous heap or message buffer as appropriate. Internal PIDs and
Ports remain zero-word immediate identities, including independently obtained
values compared with `erts_debug:same/2`.

`maps:put/3` on a received large map preserves the binary header for an
unchanged value. Keeping both map versions alive does not charge that binary
again when it survives collection.

For nonempty Flat maps, `maps:merge/2` reuses the right map when it already
contains every left key. Equal keys can also retain the left map's literal
key tuple, as on OTP. `erts_internal:map_to_tuple_keys/1` returns the original
Flat map key tuple, so its identity remains observable.

For complete `persistent_term` bindings built from supported nonempty tuples,
lists, maps, scalar identities and binaries, repeated point lookups retain the
original value. `get/0` builds fresh list and pair containers and copies keys
while retaining stored values. Replacing or erasing a retained value preserves
existing BEAM and Rust-hosted readers. Unread messages keep their original
copy purpose: retired off-heap occurrences get private copies, including
nested binary headers, while unrelated published and module-literal values
keep their aliases. Bare literal messages copy in either queue mode without a
full (Major) garbage collection; resident message shells can require that
collection.

Borrowing is selected for the complete key and value graph. Native-record,
empty-tuple, fun, resource and magic-reference bindings retain owning copies. The
[core-bif scope](../crates/dreamvm-core-bif.md) defines the
supported graph boundary.

Ordinary running-process and parked-process GCs check `max_heap_size` before
copying. A limit kill emits collection start and `gc_max_heap_size`, without
an end event or completed-GC accounting. A Minor attempt checks its limit
before Full fallback. Remote request replies preserve their original kill
ordering.

With `include_shared_binaries` enabled, the heap limit includes settled backing
credit for atomics and both counters backends. Their `info/1` memory values
report the compatible backing allocation size, separately from DREAM's physical
Rust storage. A copied magic-reference shell gains credit when collection moves
it. An unread off-heap message preserves its prior credit through collection
and dequeue until its shell is collected. Other magic payload and native
resource backing contracts remain incomplete.

`erlang:system_info(allocated_areas)` reports `[{process_heap, Bytes}]`.
`Bytes` is the requested backing size of published DREAM process heaps,
including their reserved space. It excludes borrowed module literals, external
binary owners and temporary collection candidates. Scheduler observations are
non-atomic, so concurrent allocation, process retirement and migration can
affect the result. This implementation-dependent row is neither allocator usable
bytes nor a total of all VM memory.
