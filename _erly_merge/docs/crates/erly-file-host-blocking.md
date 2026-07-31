# erly-file-host-blocking

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-file-host-core` (8) and `erly-node-blocking` (7); also depends on
`erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-file-host-core` (the host machinery), `erly-node-blocking`
(concrete `Node` and `Mailbox` types), `erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-file-host-blocking` is a thin convenience layer. It provides:

- A concrete **`FileHost` type alias** over
  `erly_file_host_core::FileHost<erly_node_blocking::Mailbox>`, hiding the
  mailbox type parameter from callers.
- A **`handle_mailbox_event`** helper that lifts a blocking
  [`MailboxEvent`] into a [`SubstrateEvent`] (via the existing
  `From<MailboxEvent>` impl in `erly-node-blocking`) and dispatches it to
  [`FileHost::handle_event`].
- Re-exports of `FileHostConfig`, `FileHostError`, and `FileRoot` from
  `erly-file-host-core`.

## Blocking-node gen_call delivery path

`erly-node-blocking` pre-decodes inbound `'$gen_call'` wire messages and
delivers them as structured `MailboxEvent::GenCall` to subscribed mailboxes
(via `dispatch_reg_send` / `dispatch_send_message` in the poll loop). The
bridge's `handle_mailbox_event` converts `GenCall` events to
`SubstrateEvent::GenCall` via `From<MailboxEvent>` and dispatches.

**Local-send path:** `Node::send(LocalName, msg)` bypasses `dispatch_reg_send`
and delivers a raw `MailboxEvent::Message` to the local mailbox. The bridge
ignores non-GenCall events (they produce no reply, matching OTP's
`gen_server` default clause). The gen_call detection path only fires for
network-received dist messages; local `send` is not the production code path
for `file_server_2` -- requests arrive from OTP peers over dist connections.

## Reply path

`reply_gen_call` on `erly-node-blocking` routes via the dist peer registry.
For a local caller pid (same node, no peer connection), the reply is silently
dropped -- correct blocking-node behaviour; a real OTP peer receives the
reply over a dist connection. Wire-shape correctness of the reply encoding is
covered by `erly-file-host-core`'s round-trip tests (which use
`StubSubstrate` to capture the reply term directly).

## Definition of done

v0.1 ships:

- **`FileHost` type alias** bound to `erly_node_blocking::Mailbox`.
- **`FileHost::pid()`** (inherited from `erly-file-host-core`): returns
  `&Pid` -- the host's registered process identity.
- **`FileHost::mailbox()`** (inherited from `erly-file-host-core`): returns
  `&mut Mailbox` -- the blocking mailbox handle drivers call
  `try_recv` / `recv` on.
- **`handle_mailbox_event`**: lifts `MailboxEvent` -> `SubstrateEvent` and
  dispatches; ignores non-GenCall events (no reply produced).
- **Re-exports**: `FileHostConfig`, `FileHostError`, `FileRoot` from
  `erly-file-host-core`.
- **Integration tests** against a real `erly-node-blocking` `Node`, exercising
  the event delivery and reply paths end-to-end.

## Test strategy

**Integration tests** (`tests/blocking_host.rs`, 8 tests) drive the bridge
with a real `erly-node-blocking::Node`; no live OTP peer required.

- `with_substrate_registers_file_server_2`: construction registers the
  host pid under `file_server_2` in the node.
- `with_substrate_fails_on_double_registration`: a second
  `FileHost::with_substrate` call on the same node returns an error.
- `handle_mailbox_event_read_file_ok_returns_ok`: a synthesised
  `GenCall` requesting a file that exists produces an ok reply.
- `handle_mailbox_event_read_file_enoent_returns_ok`: a request for a
  missing file produces an `{error, enoent}` reply (not a Rust error).
- `handle_mailbox_event_non_gencall_is_noop`: a raw `Message` event
  (not a gen_call) is silently ignored; no reply produced.
- `send_to_named_host_delivers_message_event_locally`: local
  `Node::send(file_server_2, msg)` reaches the host's mailbox.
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

Inherits the blocking node's drive-loop stance; `std::fs` runs on the
caller's drive thread.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Mailbox`, `MailboxEvent`, `Node`, `NodeError` (from
  `erly-node-blocking`) -- the node, mailbox and event types this bridge's
  public functions take and return.

## Out of scope

### Out of domain

- **`spawn_blocking` file-I/O offload.** A tokio-runtime concept (offloading
  synchronous `std::fs` to a blocking thread pool so the async executor is
  not stalled); meaningless under a blocking runtime, which has no executor
  to stall. Belongs in `erly-file-host-tokio`, where it is deferred-with-
  trigger per Open question 2 in `erly-file-host-core.md`.
- Everything in `erly-file-host-core`'s Out of domain section applies here:
  `file:consult/1` term scan, VM-side BIF wiring, Windows-specific surface,
  Salsa.

## Open questions

None beyond those tracked in `erly-file-host-core.md`.
