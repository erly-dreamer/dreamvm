# rizer-epmd-tokio

Status: ready (v0.1)
Release: v0.1
Layer: 5
Peer-OTP: tracks `rizer-epmd`'s pinned range

## What this crate is

Tokio implementation of the EPMD (Erlang Port Mapper Daemon)
client protocol. EPMD runs on each host that participates in
distributed Erlang; clients query it to discover the TCP
port a named node listens on, and visible nodes register
themselves with it on startup.

Sibling of `rizer-epmd-blocking`. Both implement the same
EPMD wire protocol; they differ only in the I/O driver.
Consumed by `rizer-erldist-tokio` for outbound peer
discovery and by `rizer-node-tokio` for inbound
registration.

## Scope

### Public surface

```rust
pub use rizer_epmd::{
    EpmdRequest, EpmdReply, NodeRecord, NodeType, Protocol,
};

pub struct EpmdClient { /* opaque */ }

impl EpmdClient {
    pub async fn connect(addr: SocketAddr)
        -> Result<Self, EpmdError>;

    pub async fn lookup(
        &mut self,
        node_name: &str,
    ) -> Result<NodeRecord, EpmdError>;

    pub async fn names(
        &mut self,
    ) -> Result<Vec<(String, u16)>, EpmdError>;

    pub async fn dump(
        &mut self,
    ) -> Result<String, EpmdError>;
}

pub struct EpmdRegistration { /* opaque, holds the connection */ }

impl EpmdRegistration {
    pub async fn register(
        addr: SocketAddr,
        node_name: &str,
        port: u16,
        node_type: NodeType,
        protocol: Protocol,
        highest_version: u16,
        lowest_version: u16,
        extra: &[u8],
    ) -> Result<Self, EpmdError>;

    pub fn creation(&self) -> u32;
    pub async fn unregister(self) -> Result<(), EpmdError>;
}

#[derive(Debug, thiserror::Error)]
pub enum EpmdError {
    #[error("epmd connect failed: {0}")]
    Connect(#[source] std::io::Error),
    #[error("epmd protocol error: {0}")]
    Protocol(String),
    #[error("node not registered: {0}")]
    NodeNotFound(String),
    #[error("io error: {0}")]
    Io(#[source] std::io::Error),
}
```

### What's in v0.1

- `lookup` / `names` / `dump` query operations.
- `register` for visible-node startup (holds the connection
  alive; EPMD treats connection close as deregistration).
- Cancellation-safe across all async methods.
- Tracing instrumentation.

### Out of scope

#### Out-of-domain
- **Blocking I/O.** Handled by `rizer-epmd-blocking`.
- **Running an EPMD server.** This crate is a client only.

#### Deferred
- None at v0.1.

## Definition of done

- [ ] `just preflight` passes.
- [ ] Layer 3 in xtask layer map.
- [ ] Differential oracle inherited from `rizer-epmd`.
- [ ] Sibling-equivalence test vs `rizer-epmd-blocking`.
- [ ] OtpFixture integration: start a real EPMD via mise;
  test lookup / names / dump / register / unregister.
- [ ] Cancellation-safety tests on every async method.
- [ ] Concurrent-lookup stress test (multiple clients
  simultaneously).

## Trust model

EPMD runs locally typically (port 4369); trust model matches
`rizer-epmd-blocking`. Decode errors surface as typed errors.

## Test strategy

- Differential against `rizer-epmd-blocking` for each
  operation.
- Real-EPMD integration via OtpFixture.
- Cancellation-safety tests.

## Performance budget

- Lookup latency: localhost ~hundreds of microseconds (one
  TCP round trip plus EPMD's per-request processing).
- Register: similar; the registration connection stays alive
  for the node's lifetime so cost is one-time.
- Memory: per-client connection state ~hundreds of bytes.

## Runtime stance

Tokio multi-thread. Same posture as `rizer-erldist-tokio`.

## Dependencies

- `rizer-epmd` (sans-io codec)
- `tokio` (1.40+, `net`, `time`, `io-util`)
- `tracing`
- `thiserror`

## Notes on shape

EPMD is a simple protocol (small framed messages, one TCP
connection per operation except register). The tokio sibling
is mechanically very close to the blocking sibling.
