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
  [Tokio host](../../examples/tokio-host) use `dreamvm` without a BEAM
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

The [Rustler NIF oracle directory](../../acceptance/rustler_oracle/) retains a stock OTP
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

## Subsystem verification highlights

The sections below summarize verified OTP-parity behaviors across ports,
sockets, garbage collection, and map sharing (see the
[compatibility matrix](beam-compat-matrix.md) for the full per-module table).

### Port lifecycle tracing

Enable future Port lifecycle events before opening a Port:

```erlang
0 = erlang:trace(new_ports, true, [ports, {tracer, self()}]).
```

- A traced birth delivers `{trace, Port, open, Owner, DriverAtom}`; closing
  delivers `{trace, Port, closed, Reason}`. `trace_info/2` reports inherited
  flags and the tracer.
- An exact Port accepts `send` tracing, including raw binary control replies in
  `{trace, Port, send, {Port, {control, Binary}}, Receiver}`.
- Future `send` defaults, Port `receive` events, `running_ports`, and the
  combined `new` target mask for Ports are not yet supported.

### Classic TCP and UDP socket behavior

- **`file:sendfile/2,5` and `inet:info/1`:** Transfers host files over
  connected classic TCP sockets while rejecting live listeners (`{error,
  enotconn}`) and invalid numeric ranges. `inet:info/1` reports `listen`,
  `open`, `connected`, and accepting states (transient connecting and driver
  busy states are omitted).
- **Backend routing (`{inet_backend, socket}`):** Putting `{inet_backend,
  socket}` first in `gen_tcp:listen/2` or `gen_tcp:connect/3,4` selects the
  modern socket backend through OTP's loaded wrappers; classic Port
  `gen_udp:recv/2,3` calls likewise honor `inet_db`'s configured backend across
  direct calls, external funs, and dynamic `apply`.
- **Options and accept inheritance:** `line_delimiter` updates line framing
  while `inet:getopts(Socket, [line_delimiter])` returns `{error, einval}` as
  on OTP; out-of-range IPv4 UDP TOS values return `{error, einval}`; and raw
  asynchronous TCP accepts inherit listener framing and binary/list modes
  (starting passive until `prim_inet:accept` applies the listener's `active`
  setting).

### Classic descriptor attachment and send queues

Attach a connected TCP descriptor without transferring ownership:

```erlang
{ok, Fd} = prim_inet:getfd(Socket),
{ok, Wrapper} = prim_inet:fdopen(tcp, inet, stream, Fd),
ok = prim_inet:ignorefd(Wrapper, true),
ok = prim_inet:ignorefd(Wrapper, false),
ok = prim_inet:close(Wrapper).
```

Verified classic descriptor-attachment and queue behaviors include:

- **Donor survival and descriptor replacement (`prim_inet:fdopen/4`):** Closing
  a wrapper leaves the donor descriptor open (while explicit shutdown still
  affects the shared descriptor), and `ignorefd/2` gates reads (returning
  `{error, einval}` on duplicate state). Re-attaching a descriptor on a
  connected TCP or UDP Port (including repeated `FDOPEN` replacements on the
  same Port) preserves socket identity, in-flight passive receives, readiness
  selections, socket family/type metadata, and active-reader gating, and leaves
  an overwritten originally owned descriptor open as OTP does.
- **Framing and byte accounting (`prim_inet:setopts/2`):** Switching packet
  modes in active mode (or switching passive input to `once`) drains complete
  buffered frames before returning, preserving any accepted option prefix if a
  later option fails. Changing the `buffer` option takes effect on the next new
  input allocation, positive passive receive lengths bound read-ahead, and
  `recv_oct` counts completed packets (including stripped length headers,
  excluding incomplete lines across timeouts or descriptor replacement).
- **Busy queues, `send_timeout_close`, and linger:** Writes into an empty
  driver queue acknowledge immediately while later writes block at busy
  watermarks (`{error, timeout}` on zero timeout; `false` on `port_command/3`
  with `nosuspend`). Blocked commands survive trapped exits and retry when
  output drains, while killing the caller retires unsent commands. Finite
  busy-send alarms survive descriptor replacement and later infinite-timeout
  connects; `send_timeout_close` discards queued tails, preserves borrowed
  donors, sends timeout replies before `tcp_closed` (once per Port in active
  mode), honors `exit_on_close` for monitor/link fanout and ownership transfers,
  and retains the original driver's linger close policy across borrowed donors.
- **Port exit flushing (`kill` vs. `killed`) and async connect completion:**
  `exit(Port, kill)` discards queued output, whereas literal `exit(Port,
  killed)` flushes accepted output while keeping the Port visible in
  `erlang:ports/0` and `port_info/1,2` (refusing new commands) until drained.
  Both deliver `killed` to links and monitors. Retained writable readiness
  events can complete an async connect against a newly attached descriptor even
  when `peername` still returns `enotconn`, matching OTP; closing a wrapper
  after write interest is withdrawn discards remaining queued bytes.

### Modern socket protocol names and batched receive

`socket:supports(protocols)` reports host protocol names and aliases, and local
stream sockets report their default protocol consistently:

```erlang
{ok, S} = socket:open(local, stream, default),
#{protocol := ip} = socket:info(S),
{ok, default} = socket:getopt(S, socket, protocol),
ok = socket:close(S).
```

`socket:recvmmsg/6` receives batched messages with payloads, source addresses,
control messages, and truncation flags, sharing `socket:recvmsg/5`'s `nowait`
selection/cancellation protocol and retaining the received batch across
allocation retries.

## Memory, GC, and map sharing

### GC accounting and heap sizing

- Running-process GC trace events emit OTP-matching keys and collection tags,
  and scheduler yields inside multi-step map updates (such as `maps:remove/2`)
  resume without re-running or double-charging.
- `recent_size` (in GC traces and `process_info(Pid,
  garbage_collection_info)`) tracks the mature young prefix; boxed integers and
  finite floats charge both header and payload words; installed message
  fragments appear in `mbuf_size` until collected into `heap_size`; stack
  readings include saved continuation words; and remote `process_info/2`
  replies build off-heap without mutating or triggering GC on the target.
- Independent term-graph copies (boxed integers, floats, refs, external
  PIDs/Ports, and Port monitor `DOWN` reasons) account for their full copied
  sizes, while internal PIDs and Ports remain zero-word immediate identities
  (`erts_debug:same/2`).

### Maps and `persistent_term` sharing

- `maps:put/3` on received large maps (`HAMT`) preserves shared binary headers
  for unchanged values across collections, and `maps:merge/2` on nonempty flat
  maps reuses the right map when it already holds every left key or retains the
  left literal key tuple (`erts_internal:map_to_tuple_keys/1`).
- `persistent_term` point lookups retain stored literal values while `get/0`
  copies list/pair/key containers and shares values; replacing or erasing
  values preserves active BEAM and Rust readers. Unread messages keep private
  copies of retired off-heap occurrences while preserving module-literal
  aliases. Native records, empty tuples, funs, resources, and magic references
  take owning copies for the complete key/value graph (see the
  [BEAM compatibility matrix](beam-compat-matrix.md)).

### Heap limits and shared-binary credit

- `max_heap_size` is checked before copying on running and parked GCs (and
  before Minor-to-Full fallback), emitting start and `gc_max_heap_size` events
  without an end event and preserving remote-reply kill ordering.
- With `include_shared_binaries` enabled, heap limits include settled backing
  credit for `atomics`, `counters`, copied magic-reference shells, and unread
  off-heap message shells (other magic payload and native resource backing
  contracts remain incomplete).
- `erlang:system_info(allocated_areas)` reports `[{process_heap, Bytes}]` for
  published DREAM process heaps (including reserved space, excluding borrowed
  literals, external binaries, and temporary collection candidates).
