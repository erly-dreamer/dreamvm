# Run Rust LiveViews through Phoenix

Tokenboard serves a counter through Phoenix's real HTTP and LiveView WebSocket
protocol. Its assigns, event enum, and escaped template are Rust application
code. The generic shipped `DreamVM.LiveView.Adapter` keeps the Phoenix socket
and its assigns as BEAM terms. No Rust service or per-view Rust state registry
owns the counter.

The `/structure` route demonstrates stateless nested and optional components,
keyed rows with editable inputs, checked HTML/SVG attributes, form events,
patch/navigation, and a native host service. Its assigns and components live in
the ordinary Phoenix socket. The service receives `HostEnvelope<Request>` from
that original channel PID and returns a typed reply; `resume_host` applies it.
There is no Rust view-state registry.

## Prepare and run

Install the repository's pinned tools with `mise install`. From the workspace
root, compile the endpoint and locked Phoenix dependencies with host Mix:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/prod"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
export MIX_DEPS_PATH="$HOME/dream-tokenboard-disk/deps"
(cd examples/tokenboard/beam && MIX_ENV=prod mise exec -- mix deps.get && MIX_ENV=prod mise exec -- mix compile)
export DREAM_OTP_ROOT="$(mise where erlang)"
export DREAM_ELIXIR_ROOT="$(mise where elixir)"
mise exec -- cargo run --manifest-path examples/tokenboard/Cargo.toml
```

Open <http://localhost:4000/>. The increment button changes the count, and the
push button sends a `counter-push` event to the client. The label contains
`<Rust & Phoenix>` and renders as escaped text. The displayed owner is the
original LiveView channel PID.
Open <http://localhost:4000/structure> to exercise the structural example.

Its diagram uses `heex_svg!` stateless fragments and keyed SVG rows inside the
parent SVG. The ordinary stock HEEx fixture independently produces the same
shape. Browser checks cover SVG namespace, escaped title/text updates and keyed
DOM identity during reorder/removal over WebSocket and forced long polling.

The terminal accepts these commands:

- `pid` prints the latest connected channel address.
- `tick` sends that channel an ordinary `tick` message from Rust. Its typed
  `handle_info` updates the count and pushes a `server-push` event.
- `snapshot` prints the structural channel's actual Phoenix-rendered HTML as
  Base64 for the differential harness.
- `retired` waits for that original channel address to disappear after a
  WebSocket leave.
- `quit` stops the VM.

The bounded observation channel retains addresses for this single-channel
example, not assigns. Open one browser connection when using the terminal
controls. `TOKENBOARD_PORT` overrides port 4000. Supplying `TOKENBOARD_CERT`
and `TOKENBOARD_KEY` selects HTTPS instead of the default loopback HTTP.
The fixed secret and unprotected endpoint are for local development.

Both HTTP and HTTPS use one ThousandIsland acceptor, sixteen connections and a
1,000 ms connection shutdown grace. These are explicit loopback application
limits. The existing supervisor escalates unfinished connections after that
grace; normal write timeouts and Phoenix drainer defaults remain unchanged. The
embedding VM retains its ordinary two-second shutdown bound. This profile does
not establish performance recovery for the framework's default 100 acceptors.
The endpoint also enables Phoenix's ordinary longpoll fallback.

`beam/` contains endpoint, router, root layout, and application supervision.
It contains no application Elixir LiveView. The router selects the shipped
adapter through `live_session` with `dreamvm_view=counter`. Host Mix is an
explicit fixture producer here; this does not establish DREAM's default
self-hosted Mix compilation behavior for Phoenix.

## Exercise the actual wire and browser

Compile the test-only stock counterpart and run the same socket transaction
on pinned OTP and DREAM:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/test"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
(cd examples/tokenboard/beam && MIX_ENV=test mise exec -- mix deps.get && MIX_ENV=test mise exec -- mix compile)
export TOKENBOARD_PLAYWRIGHT_MODULE="/path/to/installed/playwright"
export TOKENBOARD_CHROMIUM="/path/to/chromium"
CARGO_PROFILE_TEST_OPT_LEVEL=1 mise exec -- cargo test --manifest-path examples/tokenboard/Cargo.toml --test liveview_wire -- --test-threads=1
```

The separate example workspace uses the workspace's optimized test class above,
with debug assertions and overflow checks retained.

The host-contract tests use two fixed test-only routes and real native services
through the production companion. They require actual timeout/service-death
outcomes, discarded temporary assigns, monitor-DOWN cleanup without a terminate
hook, reconnect without replay, stale-reply isolation and bounded VM retirement.
Their callback implementations live only in the wire-test binary.
Successful cases explicitly stop the fixture and require `Drained`. Destructor
cleanup releases held replies and logs its outcome without panicking, including
when a preceding failed assertion has poisoned fixture state.

The automatic maximum-row resource cases use 1,024 complete six-field records
under the default budgets. One fresh VM bounds cold native template/descriptor
production, including projection, snapshots, escaping and term construction,
at 100 ms. Another measures cold/warm full Adapter preparation, requiring positive
sibling progress before/during/after and a maximum progress gap of 100 ms during
preparation. It also retains the complete preparation-plus-closure progress check,
exact raw/prepared equivalence and fixture-local projection counters across repeated
tracked/untracked Phoenix child/row closure evaluation.

Run these cases on a quiet host with the optimized test command above. The fixture
explicitly selects single scheduler topology and checks both total and online
counts; this does not establish physical same-thread placement. Observations around
40 ms for native production and 35 ms for the sibling gap support this fixture's
resource contract. Full Adapter preparation around 134/128 ms cold/warm still
misses the former 100 ms full-path latency target. That remains an unmet
optimization target; resource qualification is not a pass of that latency target
or a universal responsiveness guarantee. The counters observe this fixture's
projection methods, rather than every native call. The reviewed
[resource contract](../../docs/design/rust-liveview-structural-components.md#reviewed-resource-contract-amendment)
records this distinction.

The optional phase diagnosis runs each mode in its own fresh test process and VM,
then records one cold and one warm sample. It supplements the automatic resource
checks rather than replacing them:

```console
for phase in native adapter; do
  TOKENBOARD_HOST_PHASE="$phase" CARGO_PROFILE_TEST_OPT_LEVEL=1 mise exec -- cargo test \
    --manifest-path examples/tokenboard/Cargo.toml --test liveview_wire \
    diagnose_max_row_preparation_phases -- --ignored --test-threads=1 --nocapture
done
```

The wire tests reuse DREAM's acceptance TLS/WebSocket client. They check HTTP mount,
joined state, count-only diffs, a named event payload with escaped text, client
push, and an ordinary server message producing a null-reference `diff` event.
Each runtime reports its actual original channel identity, and the test waits
for that channel's retirement after `phx_leave` before stopping the VM.

The structural test runs independently authored ordinary `~H` templates on
stock OTP, then the Rust templates on DREAM. It compares actual Phoenix HTML
after attribute changes, optional clearing, keyed reorder/insert/delete,
string-valued forms, native host acknowledgement, server messages, patch and
navigation. It does not manufacture shared render descriptors as its oracle.
The browser test uses the packaged Phoenix JavaScript in Chromium on both
runtimes and checks actual keyed DOM identity, focus, dirty form values,
attribute removal, patch/navigation and reconnect without resubmitting host
work. Ordinary bracket-named nested form fields exercise required Strings,
deep numeric-text parsing, optional checkbox absence/presence and escaped output
on the original channel. The same browser journey runs over WebSocket and forced long-poll. Opaque
JSON identities with quoted names and backslash paths pass through ordinary
query serialization, checked Rust routes, href/action attributes, Phoenix params,
Back/Forward and reconnect. The independent stock HEEx view receives the same
values. Fragment bytes remain separate from query parameters. Playwright and Chromium must be installed; their paths are explicit
inputs rather than silently skipped coverage.

The ordinary wire journeys complete WebSocket close handshakes and require
`shutdown: Drained`. After Chromium closes its connections and the channel retires,
the browser journey also requires Drained, listener retirement and process exit
within five seconds.

A separate stalled-TLS case retains a joined WebSocket, a parked longpoll GET and
incomplete HTTP headers on a third connection through Quit. It receives the
server's TLS `close_notify` while retaining the client's write direction, without
answering WebSocket close frames. Pinned OTP's SSL application can then wait its
five-second transport-close allowance for the peer. Stopping only the endpoint
application would miss that wait: the stock counterpart explicitly stops SSL as
well. DREAM's unchanged two-second VM deadline truthfully reports `TimedOut`
for this retained-peer case; the test requires peer closure, listener retirement
and process exit within its separate bounded observation window.

The one-second HTTP connection grace does not override SSL's transport-close
policy. An embedder should inspect the actual VM shutdown outcome even after the
listener has stopped. Backpressured response shutdown requires a consumer with an
appropriately sized response and is outside this small example's proof.

The independent `StockCounterLive` exists only in `beam/test_support` and the
test-only `/stock` route. DREAM traffic uses `/` and the linked Rust callbacks;
the stock view cannot substitute for them. The existing
[Phoenix acceptance application](../../acceptance/phoenix_app/) keeps its own
routes unchanged.

The independent structural view is `beam/test_support/structural_live.ex`,
available only under `MIX_ENV=test`. Its committed real BEAM fixture is loaded
by the stock runner and DREAM. Regenerate it with the pinned tools after
compiling the test endpoint:

```console
(cd examples/tokenboard/beam && MIX_ENV=test mise exec -- mix run --no-start --no-compile -e 'source = File.read!("test_support/structural_live.ex"); for {module, bytes} <- Code.compile_string(source, "/workspace/examples/tokenboard/beam/test_support/structural_live.ex"), module == Tokenboard.StockStructuralLive, do: File.write!("../fixtures/Elixir.Tokenboard.StockStructuralLive.beam", bytes)')
mise exec -- cargo xtask normalize-fixture-paths examples/tokenboard/fixtures/Elixir.Tokenboard.StockStructuralLive.beam examples/tokenboard/beam/test_support/structural_live.ex
```

The lock intentionally retains the historical LiveView 1.1.30 oracle. A
production application must independently qualify its patched dependency graph;
this fixture is not a recommendation to deploy the historical versions.
