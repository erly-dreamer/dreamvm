# erly-epmd-blocking

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `erly-epmd`)

## What this crate is

The synchronous TCP I/O adapter for `erly-epmd`. Drives the
sans-io state machine over `std::net::TcpStream` for each of the
four EPMD transactions (`ALIVE2_REQ`, `PORT_PLEASE2_REQ`,
`NAMES_REQ`, `KILL_REQ`), owning the socket lifetime, DNS,
address-family selection, and per-transaction timeouts. No
runtime, no async, no third-party socket abstractions.

Reference: `lib/kernel/src/erl_epmd.erl` (the OTP reference
client; `do_register_node`, `get_port`, `do_get_names`, and
their `wait_for_*_reply` helpers tell us the lifecycle our
adapter must reproduce). Default port 4369 from
`erl_epmd.erl:47`'s `?erlang_daemon_port` macro; default 10s
read timeout from the `after 10000` clauses in
`wait_for_reg_reply`, `wait_for_port_reply`, and `wait_for_close`.

This is the smaller of the two blocking adapters and ships
first per the phase-4 cadence in `docs/design/02-roadmap.md`.
Together with `erly-erldist-blocking` (phase 4 item 19) it
forms the sync I/O surface for cluster introspection tools. Per ADR 0016 (adapter-crate oracle carve-out),
the discipline is *scope-doc -> skeleton -> implementation ->
integration test against a real OTP node* (no oracle: the
wire-shape oracle lives one layer down in `erly-epmd`, and
the adapter's job is only to drive bytes through it).

## Scope

Three free-function entry points for one-shot lookups, plus a
stateful `EpmdRegistration` handle for the persistent
registration socket. Surface shaped to mirror OTP's
`erl_epmd.erl` split between `register_node` (long-lived
socket whose closure unregisters the node) and the one-shot
`port_please` / `names` / (no `kill` in OTP, but exposed here
because `erly-epmd` has the encoder).

### Entry points

```text
pub fn register(
    request: &RegisterRequest,
    options: &ConnectOptions,
) -> Result<EpmdRegistration, EpmdBlockingError>;

pub fn port_please(
    name: &str,
    host: &str,
    options: &ConnectOptions,
) -> Result<PortResponse, EpmdBlockingError>;

pub fn names(
    host: &str,
    options: &ConnectOptions,
) -> Result<NamesResponse, EpmdBlockingError>;

pub fn kill(
    host: &str,
    options: &ConnectOptions,
) -> Result<KillResponse, EpmdBlockingError>;
```

`RegisterRequest`, `PortResponse`, `NamesResponse`, and
`KillResponse` are re-exported from `erly-epmd`. The adapter
adds no new wire types -- it converts bytes <-> typed values
purely by delegating to the state machine.

### `register` / `EpmdRegistration`

Registration is fundamentally different from the other
transactions because the socket *must stay open* for the
node to remain registered: per
`erts/doc/guides/erl_dist_protocol.md`'s EPMD section, the
daemon unregisters a node when the registration socket
closes. The OTP `gen_server` in `erl_epmd.erl` keeps the
socket in its state record (`#state.socket`) and closes it
only on `terminate/2`.

The adapter mirrors that with `EpmdRegistration`: a newtype
that owns the live `TcpStream` and exposes a `creation()`
accessor for the value the daemon assigned. `Drop` closes the
socket explicitly via `shutdown(Both)` so the daemon
unregisters as soon as the handle goes out of scope.

```text
pub struct EpmdRegistration {
    socket: TcpStream,
    creation: u32,
    // Plus the registered name + port, retained so a future
    // `try_reconnect` (Open question) has the data it needs.
}

impl EpmdRegistration {
    pub fn creation(&self) -> u32;
    pub fn name(&self) -> &str;
    pub fn listen_port(&self) -> u16;
    pub fn poll_alive(&mut self) -> Result<bool, EpmdBlockingError>;
    pub fn into_inner(self) -> TcpStream;
}

impl Drop for EpmdRegistration { /* shutdown(Both) */ }
```

`poll_alive` performs a non-blocking read of zero bytes (or a
peek) to detect daemon-side closure. This lets a long-running
caller notice that EPMD restarted and the registration is
gone, without spinning a separate keepalive thread. It does
*not* reconnect; reconnect policy is the caller's choice
(see Open questions).

`into_inner` exists for the rare caller that wants to take
ownership of the raw socket -- e.g. to integrate with a
custom event loop. Calling it disables the `Drop`-based
unregister, which is documented as a footgun in the method's
rustdoc.

**Localhost-only registration.** OTP's `do_register_node`
unconditionally opens to 127.0.0.1 (or `::1` for `inet6`)
regardless of which host the node claims to run on -- the
loopback connection is what proves "I am a process on this
host." Cross-host registration is not a thing; the daemon's
authentication model is "if you can connect to my loopback
you are a local process." We follow OTP exactly: `register`
ignores `ConnectOptions::address` and dials loopback. The
`address_family` setting in options selects between `127.0.0.1`
(V4) and `::1` (V6); `Auto` resolves via OS preference,
matching `erl_epmd.erl:428-431`'s `Family` switch.

### One-shot transactions (`port_please`, `names`, `kill`)

Each opens a fresh TCP connection, sends the request bytes,
reads the reply, feeds the bytes through the state machine, and
returns the typed value. `port_please` and `names` read until the
daemon closes the socket (EOF is the end-of-message marker;
`NAMES_RESP` has no length prefix). `kill` reads exactly 2 bytes.
The daemon closes the socket after every reply *except*
`ALIVE2_*_RESP`; the adapter relies on that EOF signal for the
EOF-reading entry points.

`port_please` reads to EOF: the daemon closes the socket
after emitting `PORT2_RESP`, so the closure is the natural
end-of-message marker. The reply is bounded (a few hundred
bytes at most -- name + extras), so the buffer is bounded in
practice. OTP's `wait_for_port_reply_name` (`erl_epmd.erl:
607-614`) reads to EOF the same way.

`names` reads to EOF and feeds the entire buffer through
`decode_names_response` once the daemon closes; the OTP
client in `names_loop` does the same per-chunk parsing for
no good reason (it could buffer-then-parse like we do).

`kill` reads two bytes -- `b"OK"` or `b"NO"` -- then expects
close. If the daemon is in `relaxed_command_check` mode it
honours the kill regardless of registered nodes
(`epmd_srv.c:1018-1037`); otherwise it returns `b"NO"` when
nodes are present.

### `ConnectOptions`

```text
pub struct ConnectOptions {
    pub port: u16,                 // default 4369
    pub address: Option<IpAddr>,   // skip DNS when set; ignored by `register`
    pub address_family: AddressFamily,  // V4 | V6 | Auto
    pub connect_timeout: Duration, // default 10s
    pub read_timeout: Duration,    // default 10s
    pub write_timeout: Duration,   // default 10s
}

pub enum AddressFamily { V4, V6, Auto }
```

`ConnectOptions::default()` returns the values OTP uses:
port 4369, family `Auto`, all timeouts 10s. A
`ConnectOptions::from_env()` constructor honours the two
environment variables that affect EPMD behaviour at the OTP
launcher level:

- `ERL_EPMD_PORT` -> overrides `port`. OTP processes this in
  `erts/etc/common/erlexec.c` and translates it into the
  `-epmd_port` flag, which `erl_epmd.erl:374-378`'s
  `get_epmd_port/0` reads. We honour it directly.
- `ERL_EPMD_ADDRESS` -> if set to a single IP, populates
  `address` so DNS is skipped; if set to a comma list, the
  first entry wins. This env var is read by the EPMD daemon
  (`erts/epmd/src/epmd.c`) to configure its listen addresses;
  erly reads it client-side as a convenience so tool builders
  can configure the connect address without code changes.

Other env vars OTP honours (`ERL_EPMD_DIST_HIGH`,
`ERL_EPMD_DIST_LOW`) belong on `RegisterRequest`'s
`highest_version` / `lowest_version` fields, not in
`ConnectOptions`; they are not connect-time concerns.
`ConnectOptions::from_env()` does not read those variables;
callers set version fields directly on `RegisterRequest` via
struct literal.

The host argument to `port_please` / `names` / `kill` is
resolved via `std::net::ToSocketAddrs` when
`ConnectOptions::address` is `None`. Address-family
filtering is applied to the resolved candidates: `V4` keeps
only V4 addresses, `V6` keeps only V6, `Auto` tries V4 first
then V6 (matching OTP's `inet_db:res_option(inet6)` toggle
default behaviour and the way most distributions are
configured).

### `EpmdBlockingError`

Wraps `erly-epmd::EpmdError` for state-machine errors and
adds I/O variants. `EpmdError` is re-exported at the crate root
alongside the wire types already there, so a caller matching
`EpmdBlockingError::{Encode, Decode}` can name the inner error without
a direct `erly-epmd` dependency -- as is `NameLimitKind`, the type of
`EpmdError::NameLengthExceeded`'s `kind` field, which a caller
matching one step further in has to be able to name too. No `panic!` on user input; no `unwrap` or
`expect` in non-test code except for documented
`EpmdRegistration` internal-state invariants (post-`into_inner`
use, double-consume).

```text
pub enum EpmdBlockingError {
    Resolve { host: String, source: io::Error },
    NoAddress { host: String, family: AddressFamily },
    Connect { addr: SocketAddr, source: io::Error },
    Write { source: io::Error },
    Read { source: io::Error },
    Timeout { stage: TimeoutStage },
    Closed { stage: CloseStage },
    Encode { source: erly_epmd::EpmdError },
    Decode { source: erly_epmd::EpmdError },
    RegistrationRejected { raw_result: u8 },
    InvalidEnv { var: &'static str, value: String },
    EpmdPortMismatch { got: u32, expected: u16 },
}

pub enum TimeoutStage { Resolve, Connect, Write, Read }
pub enum CloseStage { BeforeReply, MidReply }
```

`RegistrationRejected` is a separate variant rather than a
flag on a returned `EpmdRegistration` because there is no
useful handle to return for a rejected registration -- the
daemon closes the socket immediately. This flips the
`accepted()` check the sans-io crate exposes into a typed
error at the adapter boundary so callers cannot forget to
check it.

`Encode` covers request-building failures (empty name, name
too long, etc.) that surface before any bytes reach the wire.
`Decode` covers state-machine failures on the reply side.

`EpmdPortMismatch` fires when the NAMES_RESP port header
disagrees with the port we connected to. OTP's client
cross-checks this field (`erl_epmd.erl:664-671`) and returns
`{error, address}` on mismatch; we surface the same
condition as a typed error.

`InvalidEnv` fires when `ConnectOptions::from_env()` reads a
malformed `ERL_EPMD_PORT` or `ERL_EPMD_ADDRESS`. OTP's
launcher silently ignores malformed env vars; we surface them
because silently falling back to defaults has confused users
in similar tooling (an environment that sets the var to the
wrong value behaves as if it were unset, which is hard to
diagnose).

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Async runtimes.** `tokio`, `async-std`, `mio`, `socket2`
  are banned at this layer. The async sibling
  `erly-epmd-tokio` is a separate crate per the ADR 0029
  capability-triplet rule; this crate stays std-only.
- **TLS.** EPMD has no TLS variant; the protocol is plaintext
  by spec. Network-level isolation (loopback + firewall) is
  the deployment-side concern, not a library feature.
- **DNS caching.** Per-call resolution is the right primitive
  for one-shot transactions. A caller that needs caching
  resolves the host themselves and passes
  `ConnectOptions::address`. Caching at this layer would tie
  every caller to the cache invalidation strategy.
- **Connection pooling for repeat lookups.** `port_please`
  and `names` are each a few-millisecond-on-LAN one-shot;
  pooling adds bookkeeping for negligible amortised gain.
  Callers issuing many lookups in a tight loop can keep a
  resolved `IpAddr` and call repeatedly with the same
  `ConnectOptions::address` -- DNS is the slow part, not TCP
  open.
- **Reconnection / retry policy on lookup transactions.** Each
  one-shot is a `Result`; the caller decides whether to
  retry. Hardcoding a retry loop here would force the policy
  on every caller.
- **Daemon implementation.** A reimplementation of the EPMD
  daemon is a different responsibility and lives in the
  `erly-epmd-host-core` / `-blocking` / `-tokio` host crates
  (per ADR 0031 / 0032) rather than as a subsystem of this
  client adapter.
- **Salsa, async, logging.** Sans-io is the rule for protocol
  crates; adapter crates own the I/O but do not log. Per
  stewardship resilience: foundation and adapter crates do
  not log -- they return data.
- **DoS hardening.** Per stewardship trust model, we trust
  the daemon at the other end of the socket (local-only or
  authenticated peer). We bound reply size via the state
  machine's existing caps; we do not harden against a
  malicious EPMD impersonator.

### Deferred (with engineering reason)

- **Auto-reconnect on registration socket close.** OTP's
  `erl_epmd` gen_server reconnects every 2 seconds
  (`?RECONNECT_TIME`) on `tcp_closed`. Tool-builder test:
  long-running observability agents would benefit from
  auto-reconnect because EPMD restarts (admin action,
  supervised process death) should not silently break their
  visibility. Engineering reason for deferral: the reconnect
  interaction with `creation` is non-trivial. Each successful
  re-register yields a *new* creation value, which downstream
  identity types (`Pid`, `Port`, `Reference` on the dist side)
  bind to -- a process that started before the reconnect and
  keeps running after now has identity values that no longer
  match the registration. OTP's reconnect logic explicitly
  ignores the new creation (`erl_epmd.erl:340-342`'s comment
  "ignore the received creation"), accepting the inconsistency
  because OTP's distribution layer handles creation drift via
  the `DFLAG_HANDSHAKE_23` four-byte creation field. The
  concrete blocker is designing the creation-drift semantics
  for the erly identity types: either adopt OTP's ignore
  policy (document that pids/refs created before a reconnect
  are stale and must be replaced) or add a generation counter
  to the `EpmdRegistration` handle so callers can detect the
  boundary. v0.1 exposes `EpmdRegistration::poll_alive` so
  callers can notice a closed socket and re-register
  manually; the automatic loop is deferred until the
  creation-drift design is settled.
- **Custom DNS resolver injection.** Speculative ergonomics.
  The functional surface (resolve a host, connect, drive the
  transaction) is complete via std's resolver plus the
  `ConnectOptions::address` escape hatch for callers that
  want to skip DNS entirely (e.g. a CI environment that
  pre-resolves and passes an `IpAddr`). A `Resolver` trait
  for injecting alternate resolution is sugar layered on
  that complete surface; per `simplicity.md`'s
  "zero-user abstraction is worse" rule it waits for a
  concrete workflow that `address` does not cover.

## Definition of done for v0.1

- The four entry points (`register`, `port_please`, `names`,
  `kill`), the `EpmdRegistration` handle (with `Drop`
  unregistering, `creation()`, `name()`, `listen_port()`,
  `poll_alive()`, `into_inner()`), `ConnectOptions` (with
  `default()` and `from_env()` constructors), and
  `EpmdBlockingError` implemented per the surface above. No
  `unsafe`, no `panic!` on user input, no `unwrap`/`expect`
  in non-test code except for documented `EpmdRegistration`
  internal-state invariants (post-`into_inner` use,
  double-consume).
- All wire encoding / decoding delegates to `erly-epmd`. The
  adapter does not duplicate format knowledge; if a
  wire-format question surfaces in a code review here, the
  fix lives one layer down in `erly-epmd`, not here.
- `register` opens to loopback (`127.0.0.1` for V4, `::1` for
  V6, OS-preference for `Auto`) regardless of
  `ConnectOptions::address`. Documented and tested.
- `Drop` for `EpmdRegistration` calls
  `TcpStream::shutdown(Shutdown::Both)`; the daemon-side
  unregister is observable in the integration test.
- `ConnectOptions::from_env()` honours `ERL_EPMD_PORT` and
  `ERL_EPMD_ADDRESS`. Malformed values surface as
  `InvalidEnv` rather than silent fallback.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-epmd`). All five
  gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Real-OTP integration test at
  `crates/erly-epmd-blocking/tests/realotp.rs`: starts a
  real `epmd` daemon (via `mise.toml`-pinned OTP), exercises
  every entry point against it, asserts structural shape.
  Tests self-skip via inline `epmd_available()` probe --
  when `epmd` is absent from PATH the tests return early
  (pass without running) so contributors without OTP get
  green local gates; the live-differential posture per ADR
  0016 (adapter-crate oracle carve-out) is the discipline
  (no oracle file). Run with
  `cargo test -p erly-epmd-blocking --test realotp`; no
  `--ignored` flag needed.
- Unit tests against a hand-rolled in-process EPMD test
  harness (a `TcpListener` thread that emits canonical
  bytes) covering: register success, register rejected,
  port_please found / not found, names empty / multi-entry /
  long-name entry, kill ok / refused, connect timeout
  (closed listener), read timeout (slow listener), EOF
  mid-reply.
- Unit tests for `ConnectOptions::from_env()` covering: var
  unset (default), valid integer port, invalid integer port
  (`InvalidEnv`), valid IP (V4 + V6), invalid IP
  (`InvalidEnv`), comma-list address (first entry).
- Per-`EpmdBlockingError` variant unit test asserting the
  specific typed error fires for the constructed scenario.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  Per-crate at-a-glance row in `02-roadmap.md` updated.
- Per-crate-tier-update: `erly-epmd-blocking` Tier column
  in the roadmap planning table moves from `4` to `5`
  (matches the layer_map entry; the prior `4` was a planning
  estimate per the roadmap's footnote).

## Performance budget

- Workload: cold path. Each EPMD transaction is one-shot:
  registration happens once at caller startup; a port
  lookup happens once per outbound distribution connection;
  names / kill are interactive operations. The adapter never
  runs in a hot loop.
- Budget:
  - Registration: dominated by TCP connect + small write +
    small read. Sub-second on any platform.
  - Port lookup: same shape, plus DNS if no
    `ConnectOptions::address` is supplied. Sub-second on a
    LAN; bounded by DNS resolver behaviour.
  - Names: dominated by daemon-side reply size; linear in
    cluster size. A 1000-node cluster decodes in
    milliseconds.
  - Kill: two-byte read; trivial.
- Benchmarks: none. Cold-path per ADR 0015 shape 1; no
  caller presses a latency budget on a one-shot startup or
  interactive operation. A measured workload would force the
  issue.

## Test strategy

- **Unit tests against an in-process test EPMD.**
  `tests/unit.rs` provides `spawn_epmd_harness`, `spawn_epmd_emitter`,
  and `spawn_register_harness` helpers that spawn a `TcpListener`
  in a thread, accept one connection per test, read the request
  bytes, and write canned reply bytes (committed inline for the
  curious reader). Tests cover every wire branch the entry points
  can drive. The helpers are *not* a re-implementation of EPMD;
  they are per-test scripted byte-emitters.
- **Per-error unit tests.** One test per `EpmdBlockingError`
  variant: `Resolve` (host = `"this.host.does.not.exist"`),
  `NoAddress` (V6-only host with `address_family: V4`),
  `Connect` (closed port), `Write` (peer closes immediately
  after accept), `Read` (peer accepts then closes mid-reply),
  `Timeout` (peer accepts then sleeps), `Closed` (peer
  closes before any reply), `Decode` (peer emits a
  malformed reply -- the state machine's typed error
  surfaces), `RegistrationRejected` (peer emits non-zero
  result), `InvalidEnv` (parse failure).
- **Real-OTP integration test (ADR 0016 adapter posture).**
  `tests/realotp.rs` -- self-skip via inline `epmd_available()`
  probe; each test returns early (passing without running) when
  `epmd` is absent from PATH. Run with
  `cargo test -p erly-epmd-blocking --test realotp`; no
  `--ignored` flag needed. The test spins up an `epmd` from
  the `mise.toml`-pinned OTP toolchain on a free port,
  exercises register / port_please / names / kill against it,
  and asserts structural results. The test owns the `epmd`
  lifecycle (`Child::kill` on drop). This is the live-
  differential surface for the adapter; ADR 0016 explicitly
  allows it in lieu of an oracle.
- **`Drop` semantics test.** The integration test creates an
  `EpmdRegistration`, drops it, then runs `names` against
  the same EPMD and asserts the registered name is gone.
  This is the test that pins the load-bearing
  socket-closure-unregisters contract.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), adapters do not commit oracle TOMLs -- the
  wire-format truth lives in `erly-epmd`'s oracle one
  layer down. The integration test is the live differential.

## Runtime stance

`std::net` only at the public surface. No async, no
`tokio` / `async-std` / `mio` / `socket2`. No salsa, no
logging. `Send + Sync + 'static` value types throughout
(`EpmdRegistration` is `Send` because `TcpStream` is, and
the contained `String`/`u32` fields are trivially so; not
`Sync` because giving two threads a shared reference to the
registration is meaningless). The only workspace dependency
is `erly-epmd` (the sans-io codec one layer down);
`erly-symbols` is not pulled in directly or transitively,
since the v0.1 codec surface accepts `&str` for node names.

## Open questions

Deferred design decisions and speculative ergonomics, each
with the reason it is waiting. Resolved questions are removed
rather than kept for history.

1. **Auto-reconnect for `EpmdRegistration`.** Deferred. See
   Out of scope / Deferred. The blocker is the creation-drift
   design (the deferral reason articulates the choice the
   erly identity-type surface has to make first).
2. **Custom DNS resolver.** Speculative ergonomics on the
   complete `&str`-host + `address: Option<IpAddr>` surface.
   See Out of scope / Deferred.
3. **erly-symbols-typed inputs.** Speculative ergonomics. The
   current surface accepts `&str` for node names and hosts.
   A `register(node_name: &NodeName, ...)` overload (or
   trait) would let callers carrying `NodeName` skip the
   `.name()` extraction. Per `simplicity.md` it waits for a
   caller to justify the shape.
4. **Streaming names reader.** Speculative ergonomics. v0.1
   reads the `NAMES_RESP` to EOF before parsing and returns
   the full `Vec<NamesEntry>`. A streaming
   `names_iter(host: &str) -> impl Iterator<Item = NamesEntry>`
   is an iteration-pattern alternative on that complete
   surface; per `simplicity.md` it waits for a deployment
   whose measured latency is dominated by buffer-then-parse.
5. **Bound the names buffer.** v0.1 reads to EOF without an
   upper cap. A misbehaving (or malicious) EPMD could in
   principle stream forever; per stewardship trust model
   that is OOD for hardening, but a sane cap (10 MB?) would
   protect a process from accidental runaway. Trigger: a
   real failure mode is observed.

## Notes on design choices

Three load-bearing decisions, surfaced because the
alternatives are tempting:

- **`EpmdRegistration` as a Drop guard, not a method on a
  client struct.** A `Client` shape that exposed
  `register`, `port_please`, `names`, `kill` as methods
  would tempt callers to keep the `Client` alive longer
  than the registration semantically lives. Splitting
  registration into its own typed handle (with `Drop`
  closing the socket) makes the "registration is alive iff
  the handle is alive" contract syntactically obvious. The
  one-shot lookups stay free functions because there is no
  state worth threading through them; OTP's `erl_epmd`
  agrees (`port_please/2`, `names/0`, `register_node/2` are
  all module-level exports).
- **Free functions over a builder for `ConnectOptions`.**
  A `ConnectOptions::builder().port(4369).build()` shape is
  Rust-idiomatic but adds a layer of API surface for what
  is fundamentally a struct of plain fields. The `Default`
  + struct-literal pattern (matching `RegisterRequest` in
  `erly-epmd`) is consistent with this workspace's
  established shape. A builder is speculative ergonomics
  today; the concrete trigger that would justify one is a
  future field whose invariants struct-literal cannot
  enforce (an enum-validated port, a non-trivial
  cross-field constraint).
- **`from_env` honours `ERL_EPMD_PORT` and
  `ERL_EPMD_ADDRESS` only.** The full set of EPMD-related
  env vars is large (`ERL_EPMD_DIST_HIGH`,
  `ERL_EPMD_DIST_LOW`, `ERL_EPMD_RELAXED_COMMAND_CHECK`,
  ...); most belong on the `RegisterRequest`'s version
  fields or the daemon side, not on the connect-time
  options. Restricting `from_env` to the two address-shape
  vars keeps the boundary clean and the surface predictable.

## Notes on shape

The public API is designed against
`lib/kernel/src/erl_epmd.erl` as the canonical reference,
specifically:
- `do_register_node/3` (registration; localhost-only),
- `get_port/3` (port lookup),
- `get_names/1` + `do_get_names/1` + `names_loop/3` (names),
- `wait_for_reg_reply/2` + `wait_for_port_reply/2` (timeout
  shapes),
- `get_epmd_port/0` (default port + override),
- `open/1` + `open/2` (address-family selection).

The typed `EpmdRegistration` handle, `ConnectOptions`, and
`EpmdBlockingError` are this crate's choices; the lifecycle
contracts (loopback for register, EOF-terminated for the
non-`ALIVE` transactions, default port 4369) are verbatim
from the OTP source.
