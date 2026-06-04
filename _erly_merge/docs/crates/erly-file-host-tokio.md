# erly-file-host-tokio

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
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

## Definition of done

v0.1 ships:

- **`FileHost` type alias** bound to `erly_node_tokio::AsyncMailbox`.
- **`handle_mailbox_event`**: decodes raw `MailboxEvent::Message` terms via
  `decode_gen_call`, acquires `NodeSubstrateGuard`, dispatches; ignores
  non-gen_call messages (no reply produced).
- **Re-exports**: `FileHostConfig`, `FileHostError`, `FileRoot` from
  `erly-file-host-core`.
- **Integration tests** against a real `erly-node-tokio` `Node`, exercising
  the async event delivery and reply paths end-to-end.
- **Deferred carried**: `spawn_blocking` offload deferred-with-trigger per
  Open question 2.

## Test strategy

**Integration tests** (`tests/tokio_host.rs`, 8 `#[tokio::test]` functions)
drive the bridge with a real `erly-node-tokio::Node`; no live OTP peer
required.

- `with_substrate_registers_file_server_2`: construction registers the
  host pid under `file_server_2` in the node.
- `with_substrate_fails_on_double_registration`: a second
  `FileHost::with_substrate` call on the same node returns an error.
- `handle_mailbox_event_read_file_ok_returns_ok`: a synthesised
  gen_call requesting a file that exists produces an ok reply.
- `handle_mailbox_event_read_file_enoent_returns_ok`: a request for a
  missing file produces an `{error, enoent}` reply (not a Rust error).
- `handle_mailbox_event_non_gen_call_message_is_noop`: a raw
  `MailboxEvent::Message` that is not a `'$gen_call'` envelope is
  silently ignored; no reply produced.
- `send_to_named_host_delivers_message_to_host_mailbox`: local
  `Node::send(file_server_2, msg)` reaches the host's async mailbox.
- `handle_mailbox_event_list_dir_returns_ok`: a `list_dir` gen_call
  returns an `{ok, [filenames]}` reply.
- `handle_mailbox_event_get_cwd_returns_ok`: a `get_cwd` gen_call
  returns an `{ok, path}` reply.

No live OTP dependency; no `OtpFixture` self-skip needed. ADR 0036
oracle posture inherited from `erly-file-host-core`.

## Performance budget

Inherits `erly-file-host-core`'s budget; same workload (boot-path file reads,
hundreds per boot) and "don't be embarrassing" framing per ADR 0015.

## Runtime stance

Tokio-runtime bridge over `erly-file-host-core`. Currently inherits sync
`std::fs`; `spawn_blocking` offload deferred-with-trigger per Open question 2.

## Out of scope

### Deferred (with engineering reason)

- **`spawn_blocking` file-I/O offload** -- deferred-with-trigger: a consumer
  profile where drive-thread file I/O is measurable. Lands here when triggered.
  See Open question 2 in `erly-file-host-core.md`.

### Out of domain

Everything in `erly-file-host-core`'s Out of domain section applies here:
`file:consult/1` term scan, VM-side BIF wiring, Windows-specific surface,
Salsa.

## Open questions

None beyond those tracked in `erly-file-host-core.md`.
