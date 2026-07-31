# erly-code-host-blocking

Status: ready
Release: v0.1
Layer: 8

## Overview

Thin blocking-runtime bridge over `erly-code-host-core`. See
`docs/crates/erly-code-host-core.md` for the full behaviour, scope, and
design notes.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-code-host-core` (8) and `erly-node-blocking` (7); also depends on
`erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-code-host-core` (the host machinery), `erly-node-blocking`
(concrete `Node` and `Mailbox` types), `erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-code-host-blocking` is a thin convenience layer. It provides:

- A concrete **`CodeHost` type alias** over
  `erly_code_host_core::CodeHost<erly_node_blocking::Mailbox>`, hiding the
  mailbox type parameter from callers.
- A **`handle_mailbox_event`** free function that lifts a blocking
  [`MailboxEvent`] into a [`SubstrateEvent`] (via the existing
  `From<MailboxEvent>` impl in `erly-node-blocking`) and dispatches it to
  [`CodeHost::handle_event`].
- Re-exports of `CodeHostError`, `CodeHostEvent`, and `ModuleEntry` from
  `erly-code-host-core`.

## Runtime stance

Blocking. Wraps `erly-node-blocking`'s synchronous `MailboxEvent` drive loop.
All substrate ops are sync; the caller drives from a single thread.

## Blocking-node gen_call delivery path

`erly-node-blocking` pre-decodes inbound `'$gen_call'` wire messages and
delivers them as structured `MailboxEvent::GenCall` to subscribed mailboxes
(via `dispatch_reg_send` / `dispatch_send_message` in the poll loop). The
bridge's `handle_mailbox_event` converts `GenCall` events to
`SubstrateEvent::GenCall` via `From<MailboxEvent>` and dispatches to the core.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Mailbox`, `MailboxEvent`, `Node`, `NodeError` (from
  `erly-node-blocking`) -- the node, mailbox and event types this bridge's
  public functions take and return.

## Out of scope

Everything in `erly-code-host-core`'s Out of scope sections applies here.
Bridge-specific items: none.

## Definition of done

v0.1 ships:

- **`CodeHost` type alias** over `CodeHost<erly_node_blocking::Mailbox>`.
- **`handle_mailbox_event`** dispatching `MailboxEvent` to the core via
  `From<MailboxEvent>` lift.
- **Re-exports** of `CodeHostError`, `CodeHostEvent`, `ModuleEntry`.
- **11 integration tests** in `tests/queries.rs` against a real
  `erly-node-blocking` node covering registration, get_object_code hits/misses,
  is_loaded hits/misses, code_call dispatch, unrecognised-request no-reply,
  and empty-table behaviour.

## Performance budget

Inherits `erly-code-host-core`'s budget. No per-bridge overhead beyond the
`From<MailboxEvent>` conversion and one indirection into the core dispatch.

## Test strategy

`tests/queries.rs` -- 11 integration tests against a real `erly-node-blocking`
node:

- `with_substrate_registers_code_server_name`
- `with_substrate_returns_error_if_called_twice`
- `get_object_code_known_module_returns_tuple`
- `get_object_code_unknown_module_returns_error_atom`
- `is_loaded_known_module_returns_file_tuple`
- `is_loaded_unknown_module_returns_false_atom`
- `handle_mailbox_event_get_object_code_dispatches`
- `handle_mailbox_event_is_loaded_over_code_call_sends_no_reply`
- `handle_mailbox_event_unrecognised_request_sends_no_reply`
- `handle_mailbox_event_ignores_unrecognised_message`
- `empty_module_table_returns_error_for_any_module`

Unit-level dispatch tests (node-agnostic, using `StubSubstrate`) live in
`erly-code-host-core/tests/dispatch.rs`.

No separate oracle. Per ADR 0036 (host-crate oracle carve-out), this
bridge inherits `erly-code-host-core`'s deferred oracle posture
(deferred-until-harness per ADR 0036; see core Open questions).

## Open questions

None. See `erly-code-host-core` Open questions for the deferred-oracle trigger.
