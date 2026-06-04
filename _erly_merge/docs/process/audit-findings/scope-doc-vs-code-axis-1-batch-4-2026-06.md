# Scope-doc-vs-code coherence sweep -- axis-1 batch 4, 2026-06

Twelve-crate slice (code family, sys family, erpc-host pair, global family).

**Substitution:** `erly-erpc-host-core` was listed in the brief but does not
exist -- there is no crate directory and no scope doc. The erpc host family
ships as a two-crate pair (`erly-erpc-host-blocking` + `erly-erpc-host-tokio`)
with shared substrate-generic logic inlined in the blocking crate rather than
extracted to a separate core. `erly-global-host-tokio` is substituted as
item 7 in its place.

## Methodology

Same methodology as batches 1-3
(`docs/process/audit-findings/scope-doc-vs-code-axis-1-2026-06.md`).
For each crate: read the scope doc end-to-end noting Status, public surface
block, error table, behavioural guarantees, and deferred entries with their
triggers. Then run `grep -rn 'pub fn|pub struct|pub enum|pub trait|pub type|
pub const'` over the crate's `src/` directory and compare against the scope
doc's declared surface. Spot-checked method signatures in source where the
scope doc listed specific function shapes.

The existing `cargo xtask check-scope-docs` gate enforces error-table
coherence; `cargo xtask check-roadmap-status` enforces Status vs roadmap-row
coherence. This sweep targets what those gates do NOT catch: public-surface
items present in code but absent from the scope doc (or vice-versa),
method-signature drift between scope doc pseudocode and actual Rust
signatures, deferred entries that have already shipped, and Status claims that
contradict the crate's observed implementation state.

## Pre-flight: anticipated-vs-shipped check

All twelve crates in this slice carry `Status: ready`; none carry
`Status: anticipated`. No blocker on this axis.

## Findings

### erly-code

No drifts found. All nine encoders (`encode_all_loaded_call`,
`encode_which_call`, `encode_module_status_call`,
`encode_module_status_list_call`, `encode_module_status_all_call`,
`encode_purge_call`, `encode_soft_purge_call`, `encode_get_path_call`,
`encode_get_mode_call`), all nine decoders (`parse_all_loaded_reply`,
`parse_which_reply`, `parse_module_status_reply`,
`parse_module_status_list_reply`, `parse_module_status_all_reply`,
`parse_purge_reply`, `parse_soft_purge_reply`, `parse_get_path_reply`,
`parse_get_mode_reply`), all six types (`ModuleEntry`, `ModuleSource`,
`ModuleStatus`, `PurgeResult`, `SoftPurgeResult`, `CodeMode`), and the
complete `CodeError` enum (`BadRpc`, `UnexpectedReply`, `WrongElementType`,
`WrongValueType`, `UnknownAtomValue`, `UnknownCodeMode`) match the scope
doc exactly. `TermDescription` is re-exported from `erly-etf` per the
consolidation discipline. Status `ready` is appropriate.

### erly-code-host-core

**Finding 1: `handle_event` pseudocode signature in scope doc omits
  `&mut self` receiver**

- Scope doc (Scope section, In scope block): the `handle_event` entry reads:
  `CodeHost::handle_event<S: NodeSubstrate<Mailbox = M>>(&mut S, SubstrateEvent) -> Result<Option<CodeHostEvent>, CodeHostError<S::Error>>`.
  The first parameter appears as `&mut S`, implying a free function or an
  impl-on-S shape.
- Code (`crates/erly-code-host-core/src/host.rs` line 172): the actual
  signature is `pub fn handle_event<S: NodeSubstrate<Mailbox = M>>(&mut self, substrate: &mut S, event: SubstrateEvent) -> Result<Option<CodeHostEvent>, CodeHostError<S::Error>>`.
  `&mut self` is the receiver; `substrate: &mut S` and `event: SubstrateEvent`
  are the two parameters.
- Severity: **drift** (scope doc pseudocode is misleading about the
  method's structure).
- Resolution: update the scope doc's pseudocode to read
  `CodeHost::handle_event<S: NodeSubstrate<Mailbox = M>>(&mut self, substrate: &mut S, event: SubstrateEvent) -> Result<Option<CodeHostEvent>, CodeHostError<S::Error>>`.

### erly-code-host-blocking

No drifts found. The crate ships exactly the surface the scope doc declares:
a `CodeHost` type alias over `CodeHost<erly_node_blocking::Mailbox>`, a
`handle_mailbox_event` free function, and re-exports of `CodeHostError`,
`CodeHostEvent`, and `ModuleEntry`. Status `ready` is appropriate.

### erly-code-host-tokio

**Finding 2: "Asymmetry vs the blocking bridge" section describes a
  design that was not implemented**

- Scope doc ("What this crate is" and "Asymmetry vs the blocking bridge"
  sections): claims that `erly-node-tokio` does NOT pre-decode inbound
  `'$gen_call'` wire messages, that its `MailboxEvent` has no `GenCall`
  variant, and that the bridge therefore "inspects each `Message` term with
  `decode_gen_call`" to manually decode the envelope.
- Code (`crates/erly-code-host-tokio/src/lib.rs`): `handle_mailbox_event`
  does NOT call `decode_gen_call`. Instead the function doc comment states
  "The tokio node delivers inbound `'$gen_call'` messages as structured
  `MailboxEvent::GenCall` variants (mirroring `erly-node-blocking`)". It
  calls `SubstrateEvent::from(event)` via the `From<MailboxEvent>` impl in
  `erly-node-tokio::substrate_event` -- identical in shape to the blocking
  bridge.
- Code (`crates/erly-node-tokio/src/mailbox.rs` line 105): the tokio
  `MailboxEvent` DOES have a `GenCall` variant. The `From<MailboxEvent> for
  SubstrateEvent` impl in `crates/erly-node-tokio/src/substrate_event.rs`
  line 53 maps `MailboxEvent::GenCall { envelope }` to
  `SubstrateEvent::GenCall { envelope }` -- meaning pre-decoding works the
  same as the blocking node.
- The scope doc's "Dependencies" block also lists `decode_gen_call` as a
  dependency import, but the crate's `Cargo.toml` imports only
  `erly-node-tokio` (from which `decode_gen_call` is re-exported but is not
  used by this crate).
- Severity: **drift** (scope doc "Asymmetry" section is factually wrong and
  the advertised `decode_gen_call` usage is absent from the implementation).
- Resolution: replace the "Asymmetry vs the blocking bridge" section with a
  note that the tokio node now also pre-decodes `'$gen_call'` messages into
  `MailboxEvent::GenCall` variants, so this bridge is symmetric with the
  blocking bridge and uses the same `From<MailboxEvent>` lift approach.
  Remove `decode_gen_call` from the "Dependencies" block in the scope doc.

### erly-sys

No drifts found. All six encoders (`encode_get_status_call`,
`encode_get_state_call`, `encode_log_call`, `encode_statistics_call`,
`encode_suspend_call`, `encode_resume_call`), two name helpers
(`name_local`, `name_pid`), all four decoders (`parse_get_status_reply`,
`parse_get_state_reply`, `parse_log_reply`, `parse_statistics_reply`),
two additional decoders for the destructive verbs (`parse_suspend_reply`,
`parse_resume_reply`), the free function `decode_datetime`, and all types
(`SysStatus`, `SysState`, `LogFlag`, `LogReply`, `StatisticsFlag`,
`StatisticsReply`, `Statistics`, `DateTime`) match the scope doc. The
five-variant `SysError` enum (`BadRpc`, `UnexpectedReply`, `DecodeStatus`,
`DecodeStatistics`, `MissingStatisticsKey`) matches exactly. Status
`ready` is appropriate.

### erly-sys-blocking

**Finding 3 (workspace-wide pattern A instance): `rpc_timeout`,
  `set_rpc_timeout`, and `with_adapter` not in scope doc**

- See the "Workspace-wide pattern A" section below. This crate exposes all
  three accessors (`rpc_timeout`, `set_rpc_timeout` at
  `crates/erly-sys-blocking/src/client.rs` lines 62 and 69; `with_adapter`
  at line 55) but the scope doc's surface block does not list them.

Otherwise no drifts found. The six BIF methods (`get_status`, `get_state`,
`log`, `statistics`, `suspend`, `resume`), `get_status_many`, `connect`,
the ten-variant `SysClientError` enum, the `Adapter` re-export, and the
re-exported codec surface all match. Status `ready` is appropriate.

### erly-erpc-host-blocking

No drifts found. `ErpcHost::build`, `handle_event`, `handle_node_events`,
and `drain_results` match their scope doc signatures. `ErpcCall`,
`ErpcEvent::PoolShutdown`, and `ErpcHostError<E>` (`Substrate`, `PoolShutdown`)
all match. The scope doc correctly distinguishes `ErpcEvent::PoolShutdown`
(surfaced from `handle_event` when the pool's work channel is closed) from
`ErpcHostError::PoolShutdown` (returned as an error from the same path when
the enqueue fails). Status `ready` is appropriate.

### erly-erpc-host-tokio

**Finding 4: scope doc doesn't cover `build_with_reply_channel_capacity`
  and `DEFAULT_REPLY_CHANNEL_CAPACITY` in the crate-wide shape summary**

- Scope doc (Scope section, In scope block): lists `ErpcHost::build` and
  `ErpcHost::build_with_reply_channel_capacity` and
  `DEFAULT_REPLY_CHANNEL_CAPACITY` separately in the scope body, but
  the summary sentence at the top of the In scope block says only
  `ErpcHost::build(handler_fn) -> Self`. The two additional public items
  are present in the body text and in the Definition of done checklist,
  so they are covered by the scope doc; this is a conciseness issue in the
  opening summary, not a missing-coverage gap.
- Code (`crates/erly-erpc-host-tokio/src/host.rs`): `pub const
  DEFAULT_REPLY_CHANNEL_CAPACITY: usize = 1024` at line 28;
  `pub fn build_with_reply_channel_capacity` at line 142. Both are
  exported via `pub use host::{DEFAULT_REPLY_CHANNEL_CAPACITY, ErpcHost}`.
- Severity: **minor drift** (opening summary sentence incomplete; body text
  is correct).
- Resolution: update the opening summary sentence under In scope to read
  `ErpcHost::build(handler_fn) -> Self` and
  `ErpcHost::build_with_reply_channel_capacity(handler_fn, capacity) -> Self`,
  matching how the blocking sibling's scope doc opens.

**Finding 5: `ErpcEvent` absent from tokio surface -- scope doc is clear
  but not prominently flagged**

- Scope doc (Scope section, In scope block): explicitly notes "Note: there is
  no `ErpcEvent::RuntimeShutdown` or `PoolShutdown` variant."
- Code (`crates/erly-erpc-host-tokio/src/lib.rs`): exports only `ErpcCall`,
  `ErpcHostError`, `ErpcHost` -- no `ErpcEvent` type.
- This is not a drift; the scope doc correctly explains the absence. Recorded
  here for completeness as confirmation the divergence from the blocking
  sibling is intentional and documented.

### erly-global-host-tokio (substituted for erly-erpc-host-core)

No drifts found. `GlobalHost` (a wrapper struct owning a
`erly_global_host_core::GlobalHost` inner, with `Default` derived),
`new`, `new_allowing_multi_name`, `register_name` (async), `unregister_name`
(sync), `whereis_name` (async), `send` (async), `registered_names` (sync),
`registered_count` (sync), and the `GlobalHostError` type alias all match the
scope doc surface. The scope doc notes `GlobalHost::default()` as in scope,
which is satisfied by the `#[derive(Default)]` on the wrapper struct -- no
explicit impl needed. Status `ready` is appropriate.

### erly-global

No drifts found. Both encoders (`encode_registered_names_call`,
`encode_whereis_name_call`), both decoders (`parse_registered_names_reply`,
`parse_whereis_name_reply`), the `GlobalError` enum (`BadRpc`,
`UnexpectedReply`), and the `RpcEnvelope` re-export all match the scope doc.
The `GlobalError` carries `Box<Term>` (not `TermDescription`) on
`UnexpectedReply` -- this matches the scope doc's `UnexpectedReply { call, term: Box<Term> }`.
Status `ready` is appropriate.

### erly-global-host-core

No drifts found. `GlobalHost::new`, `GlobalHost::new_allowing_multi_name`,
`register_name`, `unregister_name`, `whereis_name`, `send`,
`registered_names`, `registered_count`, and the three-variant
`GlobalHostError<E>` (`Substrate`, `AlreadyRegistered`, `NotRegistered`,
`PidAlreadyRegistered`) all match the scope doc. Status `ready` is
appropriate.

**Note:** The scope doc's Surface block lists three error variants
(`Substrate`, `AlreadyRegistered`, `NotRegistered`) in the prose, then adds
a fourth (`PidAlreadyRegistered`) at the end of the same block. All four are
present in the code. Not a drift; just noting the structure for the next
reader.

### erly-global-host-blocking

No drifts found. The crate is a pure re-export bridge:
`pub use erly_global_host_core::{GlobalHost, GlobalHostError}` with no
additional wrapping. The scope doc's Surface section declares this exactly.
Status `ready` is appropriate.

---

## Workspace-wide pattern A: `rpc_timeout` / `set_rpc_timeout` /
   `with_adapter` doc gap in phase-9.5 blocking clients

Every phase-9.5 blocking client in this slice embeds a `BlockingClient<A, E>`
which exposes three accessors not declared in the respective scope docs:

- `rpc_timeout(&self) -> Duration`
- `set_rpc_timeout(&mut self, timeout: Duration)`
- `with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self`

Affected crates in this batch (confirmed by grep on `src/client.rs`):

| Crate | Lines |
|-------|-------|
| `erly-sys-blocking` | `client.rs:55,62,69` |
| `erly-code-blocking` | `client.rs:63,72,79` (within this batch's family) |
| `erly-global-blocking` | `client.rs:55,62,69` |

None of the corresponding scope docs (`erly-sys-blocking.md`,
`erly-code-blocking.md`, `erly-global-blocking.md`) mention these three
accessors in their surface block.

Prior batches reported the same gap for `erly-supervisor-blocking`,
`erly-pg-blocking`, and the instrument/trace/cover families. This is a
workspace-wide pattern: the `BlockingClient` wrapper's delegated accessors
propagate to every sibling but the scope-doc templates were never updated.

**Resolution (workspace sweep):** Add to each phase-9.5 blocking client scope
doc's surface block:

```text
- `rpc_timeout(&self) -> Duration` -- current per-call RPC timeout.
- `set_rpc_timeout(&mut self, timeout: Duration)` -- update the timeout.
- `with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self` -- non-
  connecting constructor for test injection or custom adapters.
```

This is a documentation-only fix; no code changes needed.

---

## Summary

| Crate | Findings |
|-------|----------|
| erly-code | None |
| erly-code-host-core | Finding 1 (drift: `handle_event` pseudocode signature) |
| erly-code-host-blocking | None |
| erly-code-host-tokio | Finding 2 (drift: stale "Asymmetry" section + `decode_gen_call` claim) |
| erly-sys | None |
| erly-sys-blocking | Finding 3 (workspace-wide pattern A instance) |
| erly-erpc-host-blocking | None |
| erly-erpc-host-tokio | Finding 4 (minor: opening summary sentence incomplete) |
| erly-erpc-host-tokio | Finding 5 (note: `ErpcEvent` intentionally absent, confirmed) |
| erly-global-host-tokio (sub) | None |
| erly-global | None |
| erly-global-host-core | None |
| erly-global-host-blocking | None |

**Totals:** 3 substantive drifts (Findings 1, 2, 3), 1 minor drift (Finding 4),
1 confirmatory note (Finding 5), 1 workspace-wide pattern callout (pattern A
affecting 3 crates in this slice, 10+ across the workspace).

**Standout finding:** Finding 2 (`erly-code-host-tokio` scope doc "Asymmetry"
section) is the most consequential: it describes manual `decode_gen_call`
inspection as the implementation strategy, but the actual code uses
`From<MailboxEvent>` (symmetric with the blocking bridge) because the tokio
`MailboxEvent` now has a `GenCall` variant. The scope doc's incorrect claim
would mislead anyone trying to understand the crate's design or extend it.
