# erly-code-host-tokio

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin tokio-runtime bridge over `erly-code-host-core`. See
`docs/crates/erly-code-host-core.md` for the full behaviour, scope, and
design notes.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-code-host-core` (8), `erly-node-tokio` (7), and `erly-node-substrate`
(6).

**Dependencies:** `erly-code-host-core` (the host machinery), `erly-node-tokio`
(concrete `Node`, `AsyncMailbox`, `NodeSubstrateGuard`, `decode_gen_call`),
`erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-code-host-tokio` is a thin convenience layer. It provides:

- A concrete **`CodeHost` type alias** over
  `erly_code_host_core::CodeHost<erly_node_tokio::AsyncMailbox>`, hiding the
  mailbox type parameter from consumers.
- An async **`handle_mailbox_event`** free function that inspects each
  `MailboxEvent::Message` term, decodes it as a `'$gen_call'` envelope via
  `decode_gen_call` if possible, acquires the `NodeSubstrateGuard`, and
  dispatches to `CodeHost::handle_event`.
- Re-exports of `CodeHostError`, `CodeHostEvent`, and `ModuleEntry` from
  `erly-code-host-core`.

## Runtime stance

Tokio async. Wraps `erly-node-tokio`'s async drive loop via
`NodeSubstrateGuard`. `handle_mailbox_event` is `async fn`; the consumer
awaits it from a tokio task.

## Asymmetry vs the blocking bridge

`erly-node-blocking` pre-decodes inbound `'$gen_call'` wire messages into
structured `MailboxEvent::GenCall` variants before they reach the mailbox.
**`erly-node-tokio` does NOT**: its `MailboxEvent` has no `GenCall` variant;
inbound `'$gen_call'` messages arrive as raw `MailboxEvent::Message` terms.

The bridge therefore inspects each `Message` term with `decode_gen_call`:

- `'$gen_call'` shape -> forwarded to the core as
  `SubstrateEvent::GenCall { envelope }`, handled by `reply_gen_call`.
- Anything else -> forwarded as `SubstrateEvent::Message` (the `code_call`
  path), handled or ignored by the core normally.

Non-`Message` events (exit signals, monitor-down) are silently ignored.

## Out of scope

Everything in `erly-code-host-core`'s Out of scope sections applies here.
Bridge-specific items: none.

## Definition of done

v0.1 ships:

- **`CodeHost` type alias** over `CodeHost<erly_node_tokio::AsyncMailbox>`.
- **`handle_mailbox_event`** async fn: decodes `'$gen_call'` from raw
  `Message` terms via `decode_gen_call`, acquires `NodeSubstrateGuard`,
  dispatches to the core.
- **Re-exports** of `CodeHostError`, `CodeHostEvent`, `ModuleEntry`.
- **11 async integration tests** (`#[tokio::test]`) in `tests/queries.rs`
  against a real `erly-node-tokio` node covering registration,
  get_object_code hits/misses, is_loaded hits/misses, gen_call dispatch,
  unrecognised-request no-reply, and empty-table behaviour.

## Performance budget

Inherits `erly-code-host-core`'s budget. The `decode_gen_call` inspection
on every `Message` event is one term-shape check; no additional allocation.

## Test coverage

`tests/queries.rs` -- 11 async integration tests (`#[tokio::test]`) against a
real `erly-node-tokio` node:

- `with_substrate_registers_code_server_name`
- `with_substrate_returns_error_if_called_twice`
- `get_object_code_known_module_returns_tuple`
- `get_object_code_unknown_module_returns_error`
- `is_loaded_known_module_returns_file_tuple`
- `is_loaded_unknown_returns_false`
- `handle_mailbox_event_get_object_code_dispatches`
- `handle_mailbox_event_ignores_non_code_call`
- `handle_mailbox_event_unrecognised_request_sends_no_reply`
- `handle_mailbox_event_is_loaded_over_code_call_sends_no_reply`
- `empty_table_returns_error_for_any_query`

Unit-level dispatch tests (node-agnostic, using `StubSubstrate`) live in
`erly-code-host-core/tests/dispatch.rs`.

## Open questions

None. See `erly-code-host-core` Open questions for the deferred-oracle trigger.
