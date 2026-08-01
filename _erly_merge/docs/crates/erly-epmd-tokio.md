# erly-epmd-tokio

Status: ready
Release: v0.1
Layer: 5
Peer-OTP: tracks `erly-epmd`'s pinned range

## What this crate is

Tokio implementation of the EPMD (Erlang Port Mapper Daemon)
client protocol. EPMD runs on each host that participates in
distributed Erlang; clients query it to discover the TCP
port a named node listens on, and visible nodes register
themselves with it on startup.

Sibling of `erly-epmd-blocking`. Both implement the same
EPMD wire protocol; they differ only in the I/O driver.
Consumed by `erly-erldist-tokio` for outbound peer
discovery and by `erly-node-tokio` for inbound
registration.

## Scope

### Public surface

```rust
// Re-exports from erly-epmd so callers need no direct dep.
pub use erly_epmd::{
    EpmdError, KillResponse, NameLimitKind, NamesEntry, NamesResponse,
    NodeRegistration, NodeType, OUR_DIST_HIGH, OUR_DIST_LOW, PortResponse,
    Protocol, RegisterRequest, RegisterResponse, best_version,
};

pub enum CloseStage { BeforeReply, MidReply }
pub enum TimeoutStage { Connect, Read }

pub enum EpmdTokioError {
    Connect { addr: SocketAddr, source: io::Error },
    Write { source: io::Error },
    Read { source: io::Error },
    Closed { stage: CloseStage },
    Timeout { stage: TimeoutStage },
    Encode(erly_epmd::EpmdError),
    Decode(erly_epmd::EpmdError),
    RegistrationRejected { raw_result: u8 },
    EpmdPortMismatch { got: u32, expected: u16 },
}

pub struct EpmdClient { /* opaque */ }

impl EpmdClient {
    pub fn new(addr: SocketAddr) -> Self;
    pub fn addr(&self) -> SocketAddr;

    pub async fn port_please(
        &self,
        name: &str,
    ) -> Result<PortResponse, EpmdTokioError>;

    pub async fn names(
        &self,
    ) -> Result<NamesResponse, EpmdTokioError>;

    pub async fn kill(
        &self,
    ) -> Result<KillResponse, EpmdTokioError>;

    pub async fn register(
        &self,
        request: &RegisterRequest,
    ) -> Result<EpmdRegistration, EpmdTokioError>;
}

pub struct EpmdRegistration { /* opaque, owns the socket */ }

impl EpmdRegistration {
    pub fn creation(&self) -> u32;
    pub fn name(&self) -> &str;
    pub fn listen_port(&self) -> u16;
    pub fn into_inner(self) -> TcpStream; // disables Drop unregistration
}
// impl Drop: shuts down the socket, triggering EPMD unregistration.
// impl PartialEq / Eq: compares creation, name, listen_port (not socket).
```

### What's in v0.1

- `port_please` / `names` / `kill` / `register` covering the
  full EPMD client surface.
- `EpmdRegistration` keeps the TCP socket open for the node's
  lifetime; `Drop` triggers daemon unregistration.
- Every method enforces a 10-second reply deadline on both
  TCP connect and all reads. For `port_please`, `kill`, and
  `register` this matches OTP's `after 10000` guards in
  `erl_epmd.erl` (lines 514, 563, 586). For `names` the
  10-second deadline is a defensive addition: OTP's
  `do_get_names`/`names_loop` (`erl_epmd.erl` ~660-689)
  uses bare `receive` with no `after` clause.
  Timeouts surface as `EpmdTokioError::Timeout`.
- Cancellation-safe across all async methods.
- `NAMES_RESP` port-field cross-check mirroring OTP's
  `get_epmd_port()` check in `erl_epmd.erl:664-671`.
- Real-EPMD integration tests (`tests/realotp.rs`) that
  self-skip when `epmd` is absent, per project discipline.

### Out of scope

#### Out-of-domain
- **Blocking I/O.** Handled by `erly-epmd-blocking`.
- **Running an EPMD server.** This crate is a client only.
- **Configurable timeout values.** The 10-second default
  matches OTP's documented behaviour. `ConnectOptions`-style
  configurability is a `erly-epmd-blocking` concern because
  that crate also handles DNS and address-family selection;
  the tokio sibling dials a pre-resolved `SocketAddr` and
  has no need for the extra surface. A `#[doc(hidden)]`
  `EpmdClient::with_reply_timeout` constructor exists to
  let the unit suite exercise the read-timeout path on a
  small deadline; it is not part of the supported surface.

#### Deferred
- **Registration auto-reconnect on daemon disconnect.** OTP's `erl_epmd`
  gen_server detects `{tcp_closed, Socket}` on the registration socket and
  reconnects with a 2-second backoff (`erl_epmd.erl` ~335-346, `?RECONNECT_TIME`
  = 2000ms). `EpmdRegistration` is a passive handle: when the daemon restarts
  (e.g. `epmd -kill` then relaunch) it silently holds a dead socket and keeps
  reporting stale `creation()` / `name()` / `listen_port()`; the caller only
  learns of the disconnect when an unrelated distribution operation fails.
  Deferred because transparent reconnect needs a background task (or a
  poll/liveness API) whose runtime-ownership model the caller should choose,
  not have imposed by the handle. Trigger: a long-running caller that needs
  the registration to survive a daemon restart -> add either a caller-driven
  liveness probe (`is_alive()`) or an opt-in background reconnect task.

## Definition of done

- [x] `just preflight` passes.
- [x] Layer 5 in xtask layer map.
- [x] Oracle inheritance per ADR 0016 (adapter carve-out;
  codec correctness established by `erly-epmd`'s oracle).
- [x] Sibling-equivalence via real-EPMD integration tests
  that mirror `erly-epmd-blocking`'s lifecycle test.
- [x] Real-EPMD integration tests via private `epmd` daemon;
  self-skip when toolchain unavailable.
- [x] Cancellation-safe: every method owns its connection
  end-to-end; no background tasks.
- [x] Read and connect timeouts matching OTP's 10-second
  `after` clauses in `erl_epmd.erl`.

## Trust model

EPMD runs locally (port 4369 typically). Trust model matches
`erly-epmd-blocking`. Decode errors surface as typed errors;
no panics on malformed daemon replies.

## Test strategy

- Unit tests (`tests/unit.rs`): in-process scripted-EPMD
  harness for all happy paths and error paths (encode errors,
  decode errors, premature close, port mismatch).
- Real-EPMD integration tests (`tests/realotp.rs`): private
  `epmd` daemon started for each test group; verifies
  register / port_please / names / kill lifecycle against
  a real daemon. Self-skip when `epmd` is unavailable.
- ADR 0016 adapter-crate carve-out: no committed oracle
  files; the live differential surface is the realotp suite.

## Performance budget

- Lookup latency: localhost ~hundreds of microseconds (one
  TCP round trip plus EPMD's per-request processing).
- Register: similar; the registration connection stays alive
  for the node's lifetime so cost is one-time.
- Memory: per-client state is the `SocketAddr` only (~32
  bytes). Connection state is transient per-call.

## Runtime stance

Tokio. Requires a tokio runtime for all async methods.

## Dependencies

- `erly-epmd` (sans-io codec)
- `tokio` (1.x, features: `net`, `time`, `io-util`, `rt`,
  `macros`)
- `thiserror`

## Notes on shape

EPMD is a simple protocol (small framed messages, one TCP
connection per operation except register). The tokio sibling
is mechanically close to the blocking sibling. The key
difference is timeout delivery: the blocking sibling installs
OS-level read/write timeouts via `TcpStream::set_read_timeout`;
this crate wraps each async I/O future in
`tokio::time::timeout` directly, which is more precise and
does not require restoring socket state.
