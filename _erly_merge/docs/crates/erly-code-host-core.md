# erly-code-host-core

Status: ready
Release: v0.1
Layer: 8

## What this crate is

The runtime-neutral, substrate-generic core of the `erly-code-host`
family: a local `code_server` host that responds to peer
`code:get_object_code/1` queries and the internal `{code_call, Pid, Req}`
protocol against a caller-supplied module table, replying through any
`NodeSubstrate`.

**Layer:** 8 (host tier; ADR 0031). Generic over `NodeSubstrate` (layer 6,
ADR 0034); depends additionally on `erly-symbols` (layer 1) and `erly-etf`
(layer 2). **Never bound to a concrete `erly-node`.**

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam -- this host
is generic over the substrate, never bound to a concrete `erly-node`; ADR 0034),
`erly-symbols` (`Atom`, `Pid`), `erly-etf` (`Term`). `thiserror` for the
error derive.

**Peer-OTP range:** OTP 23+. The `code_server.erl` internal-call shape
(`{code_call, Pid, Req}`), the `code_server` registered name, and the
`get_object_code` / `is_loaded` reply terms have been stable across the
supported range.

## Why a `-core` crate (the family split)

The `erly-code-host` family ships as **three** crates, not the usual two:

- **`erly-code-host-core`** (this crate) -- the substrate-generic
  `CodeHost<M>`, dispatch logic, module table, `ModuleEntry`,
  `CodeHostError<E>`, `CodeHostEvent`. No concrete-Node dependency.
- **`erly-code-host-blocking`** -- a thin bridge: `handle_mailbox_event`
  adaptor for `erly-node-blocking`'s drive loop, plus blocking-runtime
  integration tests.
- **`erly-code-host-tokio`** -- the same bridge for `erly-node-tokio`'s
  `NodeSubstrateGuard` drive loop, plus tokio-runtime integration tests.
  Uses the same `From<MailboxEvent>` lift as the blocking bridge; the tokio
  node pre-decodes `'$gen_call'` into `MailboxEvent::GenCall` variants
  symmetrically with `erly-node-blocking`.

The split mirrors `erly-file-host-core` (the first `-host-core` in the fleet).
ADR 0031 provides for `erly-<capability>-host-core` "if the seam is
load-bearing"; for code-host it is, for the same two reasons:

1. **No runtime-divergent dispatch.** The host logic (table lookup, term
   encoding, reply routing) is identical across runtimes. Duplicating it in
   two concrete-node crates is pure copy-paste against the simplicity
   discipline. Both bridges use the same `From<MailboxEvent>` lift to
   `SubstrateEvent`; the dispatch logic in the core is identical on either
   path.
2. **a BYO-substrate runtime consumes `-core` directly.** The named near-term caller is a
   BYO cooperative scheduler that implements `NodeSubstrate` on its own VM
   process table (ADR 0034). It must consume the host machinery *without*
   pulling in `erly-node-blocking` or `erly-node-tokio`. Only a node-agnostic
   crate satisfies that.

## Scope

### In scope

- `CodeHost<M>` generic over mailbox type `M`:
  - `CodeHost::with_substrate<S: NodeSubstrate<Mailbox = M>>(&mut S, Vec<ModuleEntry>)`
    -- allocates a local pid via `spawn_local_named`, atomically registering
    it as `code_server`. Returns `CodeHostError::Substrate(e)` on failure
    (e.g. the name is already taken).
  - `CodeHost::pid() -> &Pid` -- the `code_server` pid.
  - `CodeHost::mailbox() -> &mut M` -- mailbox accessor for the drive loop.
  - `CodeHost::handle_event<S: NodeSubstrate<Mailbox = M>>(&mut self, substrate: &mut S, event: SubstrateEvent) -> Result<Option<CodeHostEvent>, CodeHostError<S::Error>>`
    -- single-event dispatch. Handles `Message({code_call, ...})` and
    `GenCall { envelope }`; all other event types are silently ignored.
    Unrecognised requests produce no reply.
- Request handlers:
  - `get_object_code(&Atom) -> Term` -- `{Module, Binary, Filename}` on hit,
    `error` on miss. Served over both protocol paths. Filename encoded as an
    OTP charlist (`file:filename()` legacy shape).
  - `is_loaded(&Atom) -> Term` -- `{file, Filename}` on hit, `false` on miss.
    Direct-API only: NOT served over the `{code_call, ...}` or `GenCall`
    paths (see Design notes).
  - `all_loaded() -> Term` -- `[{Module, Filename}]`, one tuple per snapshot
    module, each `Filename` an OTP charlist matching `is_loaded`'s. Served over
    both protocol paths: `all_loaded` is a bare atom request
    (`code_server:call(all_loaded)`, `code_server.erl:354`), not a
    `{Op, Module}` tuple. Empty table returns `[]`. The read-only snapshot
    carries no preloaded / cover-compiled modules, so every entry emits a real
    filename (`code.erl:466-467,794-797`).
- `ModuleEntry` (public struct): `module: Atom`, `object_code: Vec<u8>`,
  `source_path: PathBuf`.
- `CodeHostEvent::Replied { caller: Pid }` -- surfaced when a `{code_call, ...}`
  message is dispatched and a reply is sent.
- `CodeHostError<E>` (generic over substrate error): `Substrate(E)`.
  Callers wanting to distinguish "code_server already registered" pattern-
  match on the typed substrate error (for the shipped nodes,
  `NodeError::NameAlreadyRegistered { name, .. }` with `name ==
  code_server_atom()`); no distinguishable `CodeHostError` variant for it at
  v0.1 (no caller has needed the convenience wrapper yet).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) -- the identity
  types this crate's public signatures take and return, plus the two
  `NodeSubstrate::monitor` / `local_ref` name.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.

## Out of scope

### Deferred (with engineering reason)

- **Dynamic loading / unloading**: OTP's code_server handles `load_module`,
  `purge`, `soft_purge`, `delete`, and the full module-state lifecycle. The
  host exposes a read-only snapshot table. Trigger: a caller needing
  hot-load via a custom protocol.
- **Sticky-directory enforcement**: the read-only table has no replacement
  story; sticky-directory machinery has nothing to gate. Trigger: dynamic
  loading lands.
- **Differential oracle (ADR 0008, per ADR 0036)**: a real OTP peer issuing
  code_server queries against the host would be the oracle. Deferred until
  the real-OTP-as-client harness shape lands in `erly-otp-harness`
  (`docs/design/06-concurrency-direction.md`). Interim pinning: `StubSubstrate`
  unit tests cover all dispatch shapes; bridge integration tests drive the host
  against `erly-node-blocking` and `erly-node-tokio`. See ADR 0036 and Open
  questions.

### Out of domain

- **Code path / search-path API**: `code:get_path/0`, `code:add_path/1`, etc.
  operate on filesystem search paths. Filesystem layout is the caller's
  concern; the host does not own a search path.
- **`code:which/1` semantics**: returns the loaded path or `non_existing` /
  `preloaded` / `cover_compiled`; derivable from the table but not this
  crate's dispatch surface.
- **EEP 48 documentation chunks**: the host emits BEAM bytes verbatim;
  doc-chunk decoding is `erly-beam-format`'s concern.
- **Peer protocol-version negotiation**: code_server has no such negotiation;
  the reply shapes used here are stable.
- **Salsa** (ADR 0003) -- out-of-domain; adapter crates only.

## Definition of done

v0.1 ships:

- **`CodeHost<M>`** with `with_substrate`, `pid`, `mailbox`, and
  `handle_event` as specified.
- **`get_object_code`**: `{Module, Binary, Filename}` tuple on hit, `error`
  atom on miss, over both code_call and gen_call paths.
- **`is_loaded`**: `{file, Filename}` on hit, `false` on miss, as a direct
  API only (not wired on code_call / gen_call paths per OTP's design).
- **`all_loaded`**: `[{Module, Filename}]` over both code_call and gen_call
  paths (`all_loaded` is a bare atom request), `[]` on an empty table.
- **No-reply on unrecognised requests**: faithful to `code_server:handle_call/3`
  catch-all (`code_server.erl:373-375`).
- **`ModuleEntry`**, **`CodeHostEvent`**, **`CodeHostError<E>`** as specified.
- **Unit tests via `StubSubstrate`** in `tests/dispatch.rs`: 16 tests covering
  all dispatch shapes (happy paths, no-reply paths, miss paths) without any
  concrete-Node dependency.
- **Bridge integration tests**: 11 tests in each bridge crate against a real
  `erly-node-blocking` / `erly-node-tokio` node.

## Runtime stance

Sans-io. Substrate-generic via `NodeSubstrate` (ADR 0034). Performs no I/O
itself; the drive thread is owned by the caller or bridge. No tokio or
async-std dependency.

## Performance budget

- **Workload:** small module tables (tens to low hundreds of modules); query
  rate dominated by peer-side polling.
- **Budget:** `O(1)` lookup via `HashMap<Atom, ModuleEntry>`; binary clone on
  every `get_object_code` hit (the wire shape requires it). Request dispatch
  borrows operation and module atoms, so unknown requests and lookup misses do
  not allocate tag text or clone module handles. Query, error, and registration
  paths clone shared handles for cached protocol atoms rather than allocating
  their text per call. Cold path; "don't be embarrassing" at v0.x.
- Deferred benchmarks per ADR 0015 (trigger: profiling shows host dispatch on
  a measured-hot path).

## Test strategy

- **Unit tests in `erly-code-host-core/tests/dispatch.rs`** (16 tests):
  drive `CodeHost` through `StubSubstrate` (node-agnostic, keeping the
  core free of any concrete-Node dependency even in tests). Assert
  recorded `Send` / `GenCallReply` ops for the happy paths; assert zero
  ops for the no-reply paths.
- **Inline charlist encoder tests** (`src/host.rs`, 2 tests, including
  `#[cfg(unix)]` non-UTF-8 path preservation): the only coverage for the
  charlist path encoder, a protocol-significant path.
- **Integration tests** in `erly-code-host-blocking/tests/` and
  `erly-code-host-tokio/tests/`: drive against real `erly-node-blocking`
  and `erly-node-tokio` nodes.
- **Differential oracle (ADR 0008):** deferred-with-trigger per ADR 0036.
  See Open questions.

## Design notes

### Generic over `NodeSubstrate` (ADR 0034) -- non-negotiable

`CodeHost<M>` must be generic over `S: NodeSubstrate`, never bound to a
concrete `erly-node`. It allocates and stores its own pid (`spawn_local_named`),
registers `code_server`, routes inbound events, and replies entirely through the
substrate's non-blocking operation surface. A BYO-runtime  implements
`NodeSubstrate` once and gets this host for free. See ADR 0034.

### Parameterized by the mailbox type `M`, not the substrate `S`

See the `CodeHost` struct doc comment in `src/host.rs` for the full rationale.
Short version: `erly-node-tokio` implements `NodeSubstrate` on a transient
`NodeSubstrateGuard<'a>` (a lock guard), so `CodeHost<NodeSubstrateGuard<'a>>`
cannot persist. Parameterizing by `M = S::Mailbox` (which carries no lifetime)
keeps the host long-lived. This is the same pattern as `erly-file-host-core`'s
`FileHost<M>`; see `by-design.md` for the canonical explanation.

### Two reply paths, same dispatch

Both the `{code_call, Pid, Req}` message path and the `GenCall { envelope }`
path funnel through the same `dispatch_request(&Term) -> Option<Term>` helper.
`None` means no reply, matching OTP's `code_server:handle_call/3` catch-all
(`code_server.erl:373-375`). On `Some(reply)`, the message path wraps it in
`{code_server, Reply}` per `code_server.erl:162-171`; the gen_call path
passes the bare reply term to `substrate.reply_gen_call` for tag wrapping.

### `is_loaded` is NOT a code_call / gen_call op in OTP

`code:is_loaded/1` is a direct ETS lookup at `code.erl:755` calling
`code_server:is_loaded/1` at `code_server.erl:75-79`, bypassing `gen_server`
entirely. Therefore `{is_loaded, Mod}` has no `handle_call/3` clause and falls
to the catch-all with no reply on both the code_call and gen_call paths. The
host stays faithful. Callers query loaded status via `CodeHost::is_loaded`.

### Charlist filename encoding

OTP's `file:filename()` is a charlist of raw filesystem bytes, not Unicode
codepoints (`code_server.erl` paths flow through `filename:absname/1` and
`filename:join/1` as byte sequences). `path_to_charlist` walks the path's
OS-encoded bytes via `OsStr::as_encoded_bytes` and emits one `SmallInteger`
per byte. No `Integer` branch is needed: every element is in `0..=255` by
construction. Empty paths emit `Nil`. The inverse decode lives in `erly-code`
(`decode_charlist_path`).

### Single host per node

`spawn_local_named` atomically allocates the pid and registers `code_server`,
eliminating the window where a two-step `spawn_local` + `register` leaves an
orphan pid when `register` fails. The substrate's `NameAlreadyRegistered`
surfaces through `CodeHostError::Substrate` and guards against two
`CodeHost`s on the same node (matching OTP's single `code_server` process
invariant).

## Trust model

Host tier. The host serves a caller-supplied module table; path and module
validation is the caller's concern at table construction time. The host does
not perform filesystem access; it only encodes the pre-loaded bytes the
caller supplied.

## Open questions

1. **Differential oracle trigger (ADR 0036).** The ADR-0008 oracle against a
   real OTP `code_server` client is deferred until the real-OTP-as-client
   harness shape lands in `erly-otp-harness`
   (`docs/design/06-concurrency-direction.md`). Per ADR 0036 exemplar table:
   interim pinning is `StubSubstrate` unit tests + bridge integration tests
   against the blocking and tokio nodes. Once the harness exists, run
   `cargo xtask gen-code-host-oracle` to generate the fixture corpus and add
   `tests/oracle.rs`.
