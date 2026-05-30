# erly-file-host-tokio

**Status:** ready candidate. Thin tokio-runtime bridge over
`erly-file-host-core`. See `docs/crates/erly-file-host-core.md` for the
full behaviour, scope, and design notes.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-file-host-core` (8), `erly-node-tokio` (7), and `erly-node-substrate`
(6).

**Dependencies:** `erly-file-host-core` (the host machinery), `erly-node-tokio`
(concrete async `Node`, `AsyncMailbox`, and `decode_gen_call`),
`erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-file-host-tokio` is a thin convenience layer. It provides:

- A concrete **`FileHost` type alias** over
  `erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>`, hiding the
  mailbox type parameter from consumers.
- An async **`handle_mailbox_event`** helper that decodes inbound messages,
  acquires the node's `NodeSubstrateGuard`, and dispatches to
  [`FileHost::handle_event`].
- Re-exports of `FileHostConfig`, `FileHostError`, and `FileRoot` from
  `erly-file-host-core`.

## Key asymmetry vs the blocking bridge

**`erly-node-blocking` pre-decodes `'$gen_call'` wire messages** and delivers
them as `MailboxEvent::GenCall` to subscribed mailboxes.

**`erly-node-tokio` does NOT.** Its `MailboxEvent` has no `GenCall` variant;
inbound `'$gen_call'` messages arrive as raw `MailboxEvent::Message` terms.
This is a deliberate difference in the two nodes' designs.

The tokio bridge therefore:
1. Checks for `MailboxEvent::Message(term)`.
2. Calls `decode_gen_call(&term)` to parse the `'$gen_call'` envelope.
3. Acquires `node.substrate().await` (a `NodeSubstrateGuard`).
4. Dispatches via `FileHost::handle_event(&mut sub, SubstrateEvent::GenCall { envelope })`.

Non-gen_call messages are silently ignored (no reply produced).

## `with_substrate` construction pattern

The tokio `Node`'s `NodeSubstrate` implementation is on the transient
`NodeSubstrateGuard`. Construction must hold a guard only during the call:

```rust
let mut host = {
    let mut sub = node.substrate().await;
    FileHost::with_substrate(&mut sub, root, config)?
};
// Guard dropped; host persists as FileHost<AsyncMailbox>.
```

## Reply path

`reply_gen_call` on `erly-node-tokio` routes via the dist peer sender. For a
local caller pid (same node, no peer connection), the reply is silently
dropped -- correct tokio-node behaviour; a real OTP peer receives the reply
over a dist connection. Wire-shape correctness of the reply encoding is
covered by `erly-file-host-core`'s round-trip tests.

## Future: `spawn_blocking` offload

Open question 2 from `erly-file-host-core.md`: the tokio bridge is the
natural home for an optional `spawn_blocking` offload for `std::fs` calls
(behind a `FileHostConfig` knob). Deferred-with-trigger: a consumer profile
where drive-thread file I/O is measurable.

## Out of scope

Everything in `erly-file-host-core`'s Out of scope section applies here.
