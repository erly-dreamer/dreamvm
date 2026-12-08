# erly-dist

Connect a Rust service to an Erlang or Elixir node using the distribution
protocol, without running a VM in the Rust process. erly-dist handles the
handshake and decodes the messages that travel over the connection.

Each node has a name and a creation number that distinguishes successive
incarnations. The handshake introduces the peers and authenticates them
with their shared Erlang cookie.

## Quick start

Add `erly-dist` to your `Cargo.toml`.

```toml
[dependencies]
erly-dist = "0.1"
```

Build the opening packet for an outgoing connection, entirely in memory.

```rust
use erly_dist::{DFlags, Framing, Handshake, HandshakeIdentity, HandshakeRole, NodeName};

fn main() {
    let local = HandshakeIdentity::new(
        NodeName::parse("reporter@localhost").unwrap(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("inventory@localhost").unwrap();
    let (_handshake, packet) =
        Handshake::initiate(local, peer, "example-cookie", 1, Framing::Packet2);

    let body_len = u16::from_be_bytes([packet[0], packet[1]]);
    assert_eq!(usize::from(body_len), packet.len() - 2);
}
```

The packet already carries its two-byte length prefix, so your transport
can write it as-is. The returned handshake keeps the state needed to
interpret the peer's reply.

## Drive a connection

- Pass incoming bytes to `Handshake::feed_bytes` and send each
  `HandshakeEvent::WriteBytes` back to the peer. On `HandshakeComplete`,
  `into_connection_with_remainder` preserves bytes after the last frame.
- `Connection` handles distribution frames after authentication.
  `DistMessage` describes operations such as sending a message to a process.
- The default protocol is sans-I/O. Enable `blocking` or `tokio` to use
  a TCP driver, and add `tls` for the corresponding TLS transport.
  The `quic` feature enables the QUIC transport.

The protocol implementation is pure Rust and forbids unsafe code. For a
client connecting by node name, use erly-epmd to look up the peer's port.

Licensed under `Apache-2.0`.
