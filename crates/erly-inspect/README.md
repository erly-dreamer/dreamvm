# erly-inspect

If you're building a Rust console for an Erlang cluster, you can ask which
modules are loaded, inspect a supervisor's children, or trace calls on a
running node. erly-inspect describes those operations without embedding a
VM in the console.

An Erlang remote procedure call (RPC) names a module, a function, and its
arguments. You can construct a call and interpret its reply in memory
before choosing how your console will connect.

## Quick start

Add `erly-inspect` to your `Cargo.toml`.

```toml
[dependencies]
erly-inspect = "0.1"
```

Build the request for Erlang's `code:get_mode/0` and decode a sample reply.

```rust
use erly_inspect::RpcCall;
use erly_inspect::code::{Atom, CodeMode, Term, calls::GetMode};

fn main() {
    let call = GetMode.encode();
    assert_eq!(call.module.as_str(), "code");
    assert_eq!(call.function.as_str(), "get_mode");
    assert!(call.args.is_empty());

    let reply = Term::Atom(Atom::known("interactive"));
    assert_eq!(GetMode::decode(reply).unwrap(), CodeMode::Interactive);
}
```

The empty argument list is the `/0` in the Erlang name. A peer answering
`interactive` loads modules on demand, a distinction your console can
display using the decoded Rust enum.

## From one query to a session

- `RpcCall` pairs a request encoder with a typed reply decoder. The default
  features provide these sans-I/O codecs, including `code`, `process_info`,
  `supervisor`, `system_info`, and the `pg` process-group calls.
- Choose `blocking` or `tokio` for live clients and trace, profiler, and
  allocator sessions. Live operations need a reachable peer and credentials.
- `cluster` queries multiple nodes and `anchor` arranges peer-side cleanup
  after a disconnect. The `cover` feature includes both for coverage sessions.

The crate is written in Rust and forbids unsafe code. For a dashboard that
already has a distribution connection, pass replies to the codecs directly.

Licensed under `Apache-2.0`.
