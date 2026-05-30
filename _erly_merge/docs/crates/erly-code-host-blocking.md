# erly-code-host-blocking

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.

**Purpose:** Local `code_server` participant hosted by `erly-node-blocking`.
A `CodeHost` registers a local pid as `code_server`, holds a consumer-supplied
module table, and responds to peer `code:get_object_code/1` queries via both
the internal `{code_call, Pid, Req}` path (local-process callers) and the
`gen_server:call` envelope path (peer callers via `rpc:call` or direct
`gen_server:call`). `code:is_loaded/1` is a direct ETS lookup in OTP
(`code.erl:755` -> `code_server.erl:75-79`) and is NOT served over either
protocol path; the host exposes it as a direct `CodeHost::is_loaded` method
instead.

**Peer-OTP range:** OTP 23+. The `code_server.erl` internal-call shape
(`{code_call, Pid, Req}`) and the `code_server` registered name have been
stable across the supported range. The `code:get_object_code/1` /
`code:is_loaded/1` reply terms used here are the documented public API
contract.

---

## Scope

### In scope

- `CodeHost::with_node(&mut Node, modules: Vec<ModuleEntry>) -> Result<Self, CodeHostError>`
  -- allocates a local pid, subscribes a trap-exit-false unbounded mailbox,
  registers the pid under the `code_server` atom (returns `AlreadyRegistered`
  if taken), and builds a `HashMap<Atom, ModuleEntry>` from the supplied
  modules (duplicates resolved by keeping the last entry, matching `HashMap`
  semantics).
- `CodeHost::mailbox() -> &mut Mailbox` -- mailbox accessor for the drive
  loop.
- `CodeHost::pid() -> &Pid` -- the `code_server` pid accessor.
- `CodeHost::handle_mailbox_event(MailboxEvent, &mut Node) -> Result<Option<CodeHostEvent>, CodeHostError>`
  -- single-event dispatch. Handles `Message({code_call, Pid, Req})` and
  `GenCall { envelope }`; all other event types are silently ignored.
  Unrecognised requests (including `{is_loaded, Mod}`) produce no reply,
  matching OTP's `code_server:handle_call/3` catch-all (code_server.erl:383-385).
- `CodeHost::handle_node_events(&[NodeEvent], &mut Node) -> Result<(), CodeHostError>`
  -- no-op convenience wrapper; code-server signals flow through the
  mailbox.
- Request handlers returning the OTP wire reply shape:
  - `get_object_code(&Atom) -> Term` -- `{Module, Binary, Filename}` on hit,
    `error` on miss. Served over both the `{code_call, ...}` protocol and
    `GenCall`. Filename encoded as an OTP charlist (`file:filename()` legacy
    shape).
  - `is_loaded(&Atom) -> Term` -- `{file, Filename}` on hit, `false` on
    miss. Direct-API only: NOT served over the `{code_call, ...}` protocol
    or `GenCall` (see design notes and OTP rationale in purpose section).
    Filename also charlist-encoded.
- Reply shape per protocol:
  - Internal `{code_call, Pid, Req}` -> the host sends
    `{code_server, Reply}` to the caller via `Node::send` (LocalPid or
    RemotePid routing based on caller's node atom). No reply sent for
    unrecognised requests.
  - `GenCall { envelope }` -> the host replies via `Node::reply_gen_call`
    (`gen_server:call` reply tagging). No reply sent for unrecognised
    requests.
- `ModuleEntry` (public struct): `module: Atom`, `object_code: Vec<u8>`,
  `source_path: PathBuf`. The consumer materialises one entry per module
  it wants to serve.
- `CodeHostEvent::Replied { caller: Pid }` -- per-reply observation event
  for the consumer's drive loop.
- `CodeHostError`: `Node(NodeError)`, `AlreadyRegistered`.

### Out of scope

- **Dynamic loading / unloading** (deferred-with-engineering-reason): OTP's
  code_server handles `load_module`, `purge`, `soft_purge`, `delete`, and
  the full module-state lifecycle (`current`, `old`). The host currently
  exposes a read-only snapshot table. Implementing dynamic loading requires
  interior mutability around the table (the read path is on the
  mailbox-handling thread which already has `&mut self`, so it is
  straightforward), plus deciding which OTP-side state transitions to
  model. Trigger: a consumer that wants to swap module bytes at runtime
  (e.g., a Rust-side OTP-equivalent application supporting hot-load via
  a custom protocol).
- **Loaded-module enumeration** (deferred-with-engineering-reason): OTP's
  `code:all_loaded/0` returns `[{Module, Filename}]`. The shape is
  trivial to emit from the table; the gen_call branch on `all_loaded` is
  not yet wired. Trigger: a consumer that wants peer `code:all_loaded/0`
  to enumerate the host's module table.
- **Sticky-directory enforcement** (deferred-with-engineering-reason):
  OTP's `code:stick_dir/1` / `code:unstick_mod/1` block accidental
  replacement of system modules. The host's read-only table has no
  replacement story, so sticky-directory machinery has nothing to gate.
  Trigger: dynamic loading lands.
- **Code path / search-path API** (out-of-domain): OTP's `code:get_path/0`,
  `code:add_path/1`, `code:add_pathsa/1`, etc. operate on filesystem
  search paths. Filesystem layout is the consumer's concern (the consumer
  materialises `ModuleEntry` values from wherever; the host does not own
  a search path). The host emits the supplied `source_path` verbatim in
  filenames.
- **`code:which_module_is_loaded`** (out-of-domain): there is no such
  OTP function; the closest is `code:is_loaded/1` (covered) and
  `code:which/1` which returns the loaded path or `non_existing` /
  `preloaded` / `cover_compiled`. The host implements the documented
  query shapes (`get_object_code`, `is_loaded`); `code:which/1` semantics
  could be derived from the table on demand.
- **EEP 48 documentation chunks** (out-of-domain): the host emits the BEAM
  bytes verbatim; doc-chunk decoding is `erly-beam-format`'s concern.
- **Peer protocol-version negotiation** (out-of-domain): code_server has no
  protocol-version negotiation; the reply shapes used here are stable.
- **Thread ownership** (out-of-domain): the host does not own or spawn
  threads; consumers drive it from their poll loop.

---

## Design notes

### Two reply paths, same dispatch

Both the internal `{code_call, Pid, Req}` message path and the
`MailboxEvent::GenCall { envelope }` path funnel through the same private
`dispatch_request(&Term) -> Option<Term>` helper. `None` means no reply,
matching OTP's `code_server:handle_call/3` catch-all (code_server.erl:383-385)
which logs and returns `{noreply, S}` for unrecognised calls. When `Some(reply)`
is returned, the internal path wraps it in `{code_server, Reply}` per
`code_server.erl:162-171`; the gen_call path passes the bare reply term to
`Node::reply_gen_call` for tag wrapping.

Only `get_object_code` is dispatched by this helper. `code:is_loaded/1` is NOT
a code_call op in OTP: it is a direct ETS lookup at `code.erl:755` calling
`code_server:is_loaded/1` at `code_server.erl:75-79`, bypassing gen_server
entirely. Therefore `{is_loaded, Mod}` has no `handle_call/3` clause and falls
to the catch-all with no reply on both the code_call and gen_call paths. The
host stays faithful: consumers query loaded status via the direct
`CodeHost::is_loaded` method.

### Charlist filename encoding

OTP's `file:filename()` is a charlist (list of codepoint integers) on the
wire. `path_to_charlist` walks the path string, emits `SmallInteger` for
codepoints in `0..=255` and `Integer` otherwise. Empty paths emit `Nil`.
The inverse decode lives in `erly-code` (`decode_charlist_path`).

### Single host per node

The `AlreadyRegistered` error guards against constructing two `CodeHost`s
on the same node (matching OTP's single `code_server` process invariant).
The host does not unregister the name on drop; consumers that need to
rotate hosts must call `node.unregister_name(code_server_atom)` first.

---

## Performance budget

- **Workload:** small module tables (tens to low hundreds of modules); query
  rate dominated by peer-side polling, not host-side dispatch.
- **Budget:** `O(1)` lookup via `HashMap<Atom, ModuleEntry>`; binary clone on
  every `get_object_code` hit (the wire shape requires the bytes). Cold
  path; no measurements required pre-v0.1.
- Deferred benchmarks per ADR 0015.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-blocking` | 7 | Node substrate: pid alloc, mailbox, gen_call, send, name registry |
| `erly-symbols` | 1 | `Atom`, `Pid` |
| `erly-etf` | 2 | `Term` (reply terms, charlist encoding) |
| `thiserror` | -- | error derive |

Dev: `erly-epmd-blocking` -- `NodeConfig` construction for live-node tests.

---

## Test coverage

`tests/queries.rs` -- 11 unit tests:

- `with_node_registers_code_server_name` -- name registration succeeds.
- `with_node_returns_already_registered_if_called_twice` -- second host on
  same node returns `AlreadyRegistered`.
- `get_object_code_known_module_returns_tuple` -- `{Module, Binary, Filename}`.
- `get_object_code_unknown_module_returns_error_atom` -- `error` on miss.
- `is_loaded_known_module_returns_file_tuple` -- `{file, Filename}` on hit.
- `is_loaded_unknown_module_returns_false_atom` -- `false` on miss.
- `handle_mailbox_event_get_object_code_dispatches` -- `{code_call, Pid, {get_object_code, M}}`
  routed and replied via `Node::send`.
- `handle_mailbox_event_is_loaded_over_code_call_sends_no_reply` --
  `{code_call, Pid, {is_loaded, M}}` produces no reply (OTP faithful: ETS
  lookup, not a code_call op; hits the catch-all in code_server.erl:383-385).
- `handle_mailbox_event_unrecognised_request_sends_no_reply` -- unrecognised
  `{code_call, Pid, Req}` produces no outbound send.
- `handle_mailbox_event_ignores_unrecognised_message` -- non-code_call
  messages silently dropped.
- `empty_module_table_returns_error_for_any_module` -- vacuous-table
  dispatch returns `error` / `false`.

Live differential testing against an OTP `code_server` peer is provided
through composition with `erly-otp-harness` in higher-level integration
tests.
