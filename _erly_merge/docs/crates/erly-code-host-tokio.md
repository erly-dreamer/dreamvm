# erly-code-host-tokio

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-tokio` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.

**Purpose:** Local `code_server` participant hosted by `erly-node-tokio`.
Async sibling of `erly-code-host-blocking`. A `CodeHost` registers a local
pid as `code_server`, holds a consumer-supplied module table, and responds
to the internal `{code_call, Pid, Req}` protocol used by local callers.

**Local mailbox surface only:** `erly-node-tokio` now has Mode B/C peer
connections, but this host still composes against local mailbox delivery
only. The tokio node does not yet expose a `MailboxEvent::GenCall` variant;
inbound `gen_server:call`-style code-server queries from remote peers will
land once that mailbox event branch is added. The host handles the internal
`{code_call, ...}` shape today, with the same dispatch logic ready to wire
the gen_call branch later.

**Peer-OTP range:** OTP 23+. See `docs/crates/erly-code-host-blocking.md`
for the wire-protocol contract.

---

## Scope

### In scope

- `CodeHost::with_node(&Node, modules: Vec<ModuleEntry>) -> Result<Self, CodeHostError>`
  (async) -- allocates a local pid via `Node::spawn_local`, subscribes an
  unbounded `AsyncMailbox`, and registers the pid under the `code_server`
  atom (returns `AlreadyRegistered` if taken).
- `CodeHost::mailbox() -> &mut AsyncMailbox` -- async mailbox accessor.
- `CodeHost::pid() -> &Pid` -- the `code_server` pid accessor.
- `CodeHost::handle_mailbox_event(MailboxEvent, &Node) -> Result<Option<CodeHostEvent>, CodeHostError>`
  (async) -- handles `Message({code_call, Pid, Req})`. All other event
  types are silently ignored.
- `CodeHost::handle_node_events(&[NodeEvent], &Node) -> Result<(), CodeHostError>`
  (async) -- no-op convenience wrapper; signals flow through the mailbox.
- Request handlers (sync methods on `&self`; no I/O):
  - `get_object_code(&Atom) -> Term` -- `{Module, Binary, Filename}` on hit,
    `error` on miss. Served over the `{code_call, ...}` protocol AND
    callable directly.
  - `is_loaded(&Atom) -> Term` -- `{file, Filename}` on hit, `false` on miss.
    Direct-API only: OTP's `code_server` does not serve `is_loaded` over the
    `{code_call, ...}` protocol (see design notes), so the host does not
    either.
- Internal protocol reply: `{code_server, Reply}` sent via `Node::send`
  using `LocalPid` / `RemotePid` routing based on the caller's node atom.
- Filename encoding as OTP charlist (codepoint list).
- `ModuleEntry` (public struct): `module: Atom`, `object_code: Vec<u8>`,
  `source_path: PathBuf`.
- `CodeHostEvent::Replied { caller: Pid }` -- per-reply observation event.
- `CodeHostError`: `Node(NodeError)`, `AlreadyRegistered`.

### Out of scope

Same axes as `erly-code-host-blocking`, plus the mailbox-event note below:

- **Inbound `gen_server:call` from remote peers** (deferred-with-engineering-
  reason): remote-peer `gen_call` envelopes do not flow to local mailboxes
  yet. This host gains a `MailboxEvent::GenCall { envelope }` branch using
  `Node::reply_gen_call` once the tokio node exposes that event, mirroring
  the blocking sibling's dispatch. Trigger: gen_call mailbox events in
  `erly-node-tokio`.
- **Dynamic loading / unloading** (deferred-with-engineering-reason; same
  as blocking sibling).
- **Loaded-module enumeration (`code:all_loaded/0`)** (deferred-with-
  engineering-reason; same as blocking sibling).
- **Sticky-directory enforcement** (deferred-with-engineering-reason;
  depends on dynamic loading).
- **Code path / search-path API** (out-of-domain; the host does not own
  a filesystem search path).
- **`code:which_module_is_loaded`** (out-of-domain; not an OTP function).
- **EEP 48 documentation chunks** (out-of-domain; `erly-beam-format`'s
  concern).
- **Peer protocol-version negotiation** (out-of-domain; the wire shapes
  used here are stable across the supported OTP range).
- **Task ownership** (out-of-domain; consumers drive from their async loop).

---

## Design notes

A private `dispatch_request(&Term) -> Option<Term>` helper maps an inbound
`{code_call, ...}` request to a reply; the internal-protocol path wraps the
reply in `{code_server, Reply}` before sending. `None` means no reply (the
caller must not be answered), matching OTP's `code_server` catch-all which
returns `{noreply, S}` for unrecognised calls (code_server.erl:373-375).

Only `get_object_code` is dispatched over `{code_call, ...}`. This mirrors
OTP's `code_server:handle_call/3` (code_server.erl:358-375), which serves
`get_object_code` / `get_object_code_for_loading` / `stop` / `finish_loading`
and nothing else. `code:is_loaded/1` is deliberately NOT a code_call op in
OTP: it is a direct ETS lookup (code.erl:755 -> code_server.erl:75-79), so a
real `code_server` would log-and-drop a `{code_call, _, {is_loaded, Mod}}`
message with no reply. The host stays faithful -- `is_loaded` over code_call
falls through to the no-reply path. Loaded status is queried via the direct
`CodeHost::is_loaded` method.

See `docs/crates/erly-code-host-blocking.md` for the full design notes and
filename-encoding rationale.

### Drive loop integration

`CodeHost` does not own a task. The consumer drives it from their async
loop:

```rust
loop {
    let event = code.mailbox().recv().await.expect("mailbox alive");
    code.handle_mailbox_event(event, &node).await?;
}
```

### Mode A symmetry

The tokio host deliberately mirrors the blocking sibling's public surface
(`with_node`, `mailbox`, `pid`, `handle_mailbox_event`, `handle_node_events`,
`get_object_code`, `is_loaded`, `CodeHostEvent`, `CodeHostError`) so the
gen_call branch can land without breaking consumers when Mode B/C arrives.

---

## Performance budget

Same as the blocking sibling: small module tables, `O(1)` hash lookup, cold
path. No measurements required pre-v0.1; deferred benchmarks per ADR 0015.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-tokio` | 7 | Async node substrate: pid alloc, async mailbox, send, name registry |
| `erly-symbols` | 1 | `Atom`, `Pid` |
| `erly-etf` | 2 | `Term` (reply terms, charlist encoding) |
| `thiserror` | -- | error derive |
| `tokio` | -- | `sync`, `rt`, `macros` features |

Dev: `tokio` (`rt-multi-thread`, `macros`) for `#[tokio::test]`.

---

## Test coverage

`tests/queries.rs` -- 9 async unit tests (`#[tokio::test]`):

- `with_node_registers_code_server_name`
- `with_node_returns_already_registered_if_called_twice`
- `get_object_code_known_module_returns_tuple`
- `get_object_code_unknown_module_returns_error`
- `is_loaded_known_module_returns_file_tuple`
- `is_loaded_unknown_returns_false`
- `handle_mailbox_event_get_object_code_dispatches`
- `handle_mailbox_event_ignores_non_code_call`
- `empty_table_returns_error_for_any_query`

Live differential testing against an OTP `code_server` peer is provided
through composition with `erly-otp-harness` once Mode B/C lands.
