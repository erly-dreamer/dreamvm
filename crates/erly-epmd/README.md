# erly-epmd

Look up the port of an Erlang node before opening a distribution
connection. erly-epmd lets a Rust client speak to the Erlang Port Mapper
Daemon (EPMD) without embedding a VM.

A node such as `inventory@localhost` registers its short name and listening
port with EPMD. A client contacts that host's mapper and asks for
`inventory`, so it doesn't have to know the node's port ahead of time.

## Quick start

Add `erly-epmd` to your `Cargo.toml`.

```toml
[dependencies]
erly-epmd = "0.1"
```

Encode a lookup and interpret the reply for a missing registration.

```rust
use erly_epmd::{PortResponse, decode_port_response, encode_port_please};

fn main() {
    let request = encode_port_please("inventory").unwrap();
    assert_eq!(&request[3..], b"inventory");

    let reply = decode_port_response(&[119, 1]).unwrap();
    assert!(matches!(reply, PortResponse::NotFound { result: 1 }));
}
```

The lookup contains only the short name. The two reply bytes say that
EPMD answered but had no registration for it, which a client can report
separately from a failure to reach the daemon.

## Register, resolve, or host

- `RegisterRequest`, `encode_register`, and `decode_register_response`
  cover node registration. Keep the registration connection open for as
  long as the node should stay discoverable.
- `encode_port_please` and `decode_port_response` cover port lookup.
  `encode_names` and `decode_names_response` list registered names.
- `host` adds a daemon state machine for maintaining registrations.
  `blocking` and `tokio` add clients that drive the protocol over sockets.
- The default `cookie` feature supplies helpers for Erlang cookie files
  used by distribution clients.

The protocol codecs are pure Rust, forbid unsafe code, and operate on
buffers. Choose a socket adapter when you're ready to make a live query.

Licensed under `Apache-2.0`.
