# Scope-doc-vs-code coherence sweep -- axis-1, 2026-06

Twelve-crate slice (foundation + protocol + node tiers + harness).

## Methodology

For each crate: read the scope doc end-to-end noting Status, public
surface block, error table, behavioural guarantees, and deferred
entries with their triggers. Then run `grep -rn 'pub fn|pub struct|
pub enum|pub trait|pub type|pub const'` over the crate's `src/`
directory and compare against the scope doc's declared surface.
Spot-checked method signatures in source where the scope doc listed
specific function shapes.

The existing `cargo xtask check-scope-docs` gate enforces error-table
coherence; `cargo xtask check-roadmap-status` enforces Status vs
roadmap-row coherence. This sweep targets what those gates do NOT
catch: public-surface items present in code but absent from the scope
doc (or vice-versa), method-signature drift between scope doc
pseudocode and actual Rust signatures, deferred entries that have
already shipped, and Status claims that contradict the crate's
observed implementation state.

## Findings

### erly-etf

**Finding 1: `TermDescription::AtomCacheRef` variant not in scope doc**

- Scope doc (Scope section, `TermDescription` block): lists the
  variants as "Atom, Integer, Tuple { arity }, List { length }, Pid,
  Port, Map { size }, NativeRecord { fields }, Binary { size },
  OtherShape (the catch-all)". No `AtomCacheRef` variant mentioned.
- Code (`crates/erly-etf/src/term_shape.rs` line 71): an additional
  `AtomCacheRef { index: u8 }` variant is present and exported.
  `describe_term` maps `Term::AtomCacheRef(_)` to this variant at
  line 120.
- Severity: **drift**
- Resolution: add `AtomCacheRef { index: u8 }` to the
  `TermDescription` variant list in the scope doc's Scope section,
  with the same one-line explanation the code doc comment carries
  ("arrived here means an upstream invariant was violated; surfaced
  as data so forensic diagnostic paths stay live").

**Finding 2: `term_to_i64` public function not in scope doc**

- Scope doc (Scope section, helpers block): lists `term_to_u64` and
  the seven `expect_*` / `decode_string` helpers. No `term_to_i64`
  mention.
- Code (`crates/erly-etf/src/term_shape.rs` line 209): `pub fn
  term_to_i64(t: &Term) -> Option<i64>` is exported, handling
  signed integer extraction.
- Severity: **drift**
- Resolution: add `term_to_i64` to the helpers block alongside
  `term_to_u64`, noting it covers the signed extraction path.

### erly-symbols

No drifts found. The public surface -- all ten identity types
(`Atom`, `ModuleRef`, `Pid`, `Port`, `Ref`, `NodeName`,
`FunctionRef`, `TypeRef`, `MonitorTarget`, `Mfa`), all four module
conversion helpers, the atom-quoting predicates, `REF_MAX_IDS`,
and all error types -- matches what the scope doc declares.
`Deferred: none` is accurate. Status `ready` is appropriate.

### erly-beam-format

No drifts found. `ParsedBeam`, the structural chunk decoders (`ExpT`,
`ImpT`, `LocT`, `Line`, `Attr`, `CInf`, `Dbgi`, `Docs`, `LitT`),
`module_md5`, `module_md5_from_chunks`, `probe`, `BeamError`,
`EncodeError`, and the `DebugInfo` enum all match the scope doc
surface. Deferred entries (fuzz target, benchmark suite, owned
`ParsedBeam`, whole-file gzip, structural re-encode) are genuinely
unbuilt. Status `ready` is appropriate.

### erly-erldist

**Finding 3: `into_connection_with_remainder` deferred but already
shipped**

- Scope doc (Open questions, item 2): frames the additive shape
  `into_connection_with_remainder(self) -> (Connection, Vec<u8>)` as
  something that "lands if an adapter pattern surfaces friction."
  The open-question text still reads as if the method does not exist.
- Code (`crates/erly-erldist/src/handshake.rs` line 767): `pub fn
  into_connection_with_remainder(self) ->
  Result<(Connection, Vec<u8>), Box<Handshake>>` is fully
  implemented and exported.
- Severity: **drift** (deferred entry already shipped)
- Resolution: close Open Q2 with the same "Resolved" treatment used
  for other resolved questions (e.g. Open Q1's initiator-side
  `peer_creation`). Remove or strike-through the "lands if" framing;
  document the actual shipped signature.

**Finding 4: `Connection::establish` public constructor shipped but
  not in erly-erldist scope doc**

- Scope doc: `Connection` is described via its `feed_bytes` /
  `send` / `send_tick` / `into_connection` surface. No
  `Connection::establish` mention.
- Code (`crates/erly-erldist/src/connection.rs` line 282): `pub fn
  Connection::establish(negotiated_flags: DFlags, local_creation:
  u32, peer_creation: u32) -> Self` is exported. (Note: this also
  resolves `erly-erldist-blocking` Open Q3's trigger condition -- see
  erly-erldist-blocking finding below.)
- Severity: **drift**
- Resolution: add `Connection::establish` to the Entry points section
  of the scope doc with its signature and purpose (direct
  construction of a post-handshake `Connection` for test use and the
  `AllowSimultaneous` acceptor path that previously needed an
  in-memory loopback pair).

### erly-erldist-blocking

**Finding 5: `Connection::establish` open question still framed as
  unresolved**

- Scope doc (Open questions, item 3): the trigger condition is
  "expose `Connection::establish(negotiated_flags, local_creation,
  peer_creation)` as a public constructor in `erly-erldist`." The
  question is still framed as open.
- Code: `Connection::establish` now exists (see erly-erldist Finding
  4 above). The blocker the open question was waiting on has landed.
- Severity: **cosmetic** (open question tracking note, not an API
  gap)
- Resolution: close Open Q3 with a "Resolved: `Connection::establish`
  now public in `erly-erldist`" note and document whether the
  in-memory TCP pair was replaced or retained.

**Finding 6: `DistListenerNoEpmd` / `bind_without_epmd` not in
  Scope surface block**

- Scope doc (Scope section, code block): declares `DistListener`
  with its `bind` constructor and the acceptor surface. The
  Implementation notes summary (line 46) mentions
  `DistListener + DistListenerNoEpmd` in a single summary line,
  but the Scope section's code block does not list
  `DistListenerNoEpmd` or `bind_without_epmd` with their
  signatures.
- Code: `pub fn bind_without_epmd(...)` and `pub struct
  DistListenerNoEpmd` (with `local_addr`, `epmd_registered_port`,
  `set_accept_predicate`, `accept`, `accept_with_timeout`) are
  exported from `crates/erly-erldist-blocking/src/lib.rs` line 56.
  `DistListenerNoEpmd` is `#[doc(hidden)]`.
- Severity: **cosmetic** (`doc(hidden)` marks it as intentionally
  non-prominent; test-only utility, not part of the production
  surface)
- Resolution: either add a short stub entry in the Scope section's
  Acceptor block noting `DistListenerNoEpmd` / `bind_without_epmd`
  as the test-only acceptor variant, or add it to an explicit
  "Test utilities (not part of the production surface)" callout.

### erly-erldist-tokio

No drifts found. The public surface block in the scope doc
accurately mirrors the exported types (`DistConnection`,
`ConnectOptions`, `AcceptOptions`, `AcceptDecision`, `DistListener`,
`DistListenerNoEpmd`, `AcceptedDistHandshake`,
`DistConnectionEvent`, `DistConnectionStats`, `DistTokioError`,
`AliveResolution`, `WaitPendingResolver`, `DynamicNameAssigner`,
and the async entry points `connect`, `connect_at`, `bind`,
`bind_without_epmd`). All DoD checkboxes are ticked. Status
`ready (v0.1)` is appropriate.

### erly-rpc

**Finding 7: `RpcEnvelope` public type not in scope doc**

- Scope doc: the Scope section lists all entry points and identity
  types. `RpcEnvelope` is not mentioned anywhere in the scope doc.
- Code (`crates/erly-rpc/src/envelope.rs` line 25, exported via
  `crates/erly-rpc/src/lib.rs`): `pub struct RpcEnvelope { module:
  Atom, function: Atom, args: Term, label: &'static str }` is fully
  public. It is the shared envelope type consumed by
  `erly-rpc-blocking::BlockingClient::run_rpc` and
  `erly-rpc-tokio::AsyncClient::run_rpc`.
- Severity: **drift**
- Resolution: add `RpcEnvelope` to the Scope section's identity
  types or entry points block with a note that it is the shared
  call-descriptor passed to driver-tier `run_rpc` methods.

**Finding 8: `is_badrpc` public helper not in scope doc**

- Scope doc: the helpers / entry points section does not mention
  `is_badrpc`.
- Code (`crates/erly-rpc/src/helpers.rs` line 66): `pub fn
  is_badrpc(term: &Term) -> Option<&Term>` is exported. This is the
  canonical `{badrpc, Reason}` detector lifted from `erly-cluster`
  and mandated by CLAUDE.md's `is_badrpc` pitfall entry.
- Severity: **drift**
- Resolution: add `is_badrpc` to the scope doc Scope section with
  its signature and the note that it surfaces the `{badrpc, Reason}`
  shape RPC consumers must check before success-path parsing.

### erly-rpc-blocking

No drifts found. `drive`, `DriveError`, `BlockingClient`,
`BlockingError`, `DEFAULT_RPC_TIMEOUT` all match the scope doc
declarations. DoD checkboxes are ticked. Status `ready` is
appropriate.

### erly-rpc-tokio

No drifts found. `AsyncRpcDriver`, `AsyncClient`, `drive_loop`,
`StepResult`, `ClosedReason`, `CallOutcome`, `DriverCmd`,
`DriverEvent`, `DriverConfig`, `ProactiveCancel`, `DriveError`,
`ShutdownResult`, `DEFAULT_RPC_TIMEOUT` all match the scope doc
block. The two deferred DoD checkboxes (multi-pending stress test,
backpressure test) are genuinely unimplemented -- confirmed by
absence of multi-slot async mock in the harness. Status `ready
(v0.1)` is appropriate.

### erly-node-blocking

**Finding 9: `subscribe` return type in scope doc differs from code**

- Scope doc (Public surface block, line 534): `pub fn subscribe(&mut
  self, pid: Pid) -> Option<Mailbox>`.
- Code (`crates/erly-node-blocking/src/node.rs` line 560): `pub fn
  subscribe(&mut self, pid: Pid) -> Result<Mailbox, NodeError>`.
- Severity: **blocker** (callers matching on `Option` will fail to
  compile against the real API)
- Resolution: update the scope doc's Public surface block to reflect
  `Result<Mailbox, NodeError>`.

**Finding 10: `local_ref` return type in scope doc differs from code**

- Scope doc (Public surface block, line 521): `pub fn
  local_ref(&mut self) -> Reference`.
- Code (`crates/erly-node-blocking/src/node.rs` line 474): `pub fn
  local_ref(&mut self) -> Ref`.
- Note: `Ref` is the canonical `erly-symbols` type name;
  `Reference` is how the scope doc (and many inline comments) spell
  it informally. The scope doc consistently uses `Reference` as an
  alias for `Ref` throughout. This is a naming inconsistency in the
  scope doc rather than a true type mismatch.
- Severity: **cosmetic** (naming inconsistency; both refer to the
  same `erly_symbols::Ref` type)
- Resolution: normalise the scope doc to use `Ref` (the canonical
  Rust identifier) throughout, matching `erly-symbols`'s declared
  type name.

**Finding 11: `connect` return type in scope doc differs from code**

- Scope doc (Public surface block, lines 617-620): `pub fn connect(
  &mut self, peer: &NodeName) -> Result<&mut erly_erldist_blocking::
  DistConnection, NodeError>`.
- Code (`crates/erly-node-blocking/src/node.rs` line 1738): `pub fn
  connect(&mut self, peer: &NodeName) -> Result<(), NodeError>`.
- Severity: **blocker** (callers expecting a returned
  `DistConnection` reference will fail to compile)
- Resolution: update the scope doc to reflect `Result<(), NodeError>`
  and note that direct access to the peer's `DistConnection` uses
  `connect_at_addr` or is obtained via the pool surface.

**Finding 12: `node_down_reason_term` public free function not in
  scope doc**

- Scope doc: not mentioned anywhere.
- Code (`crates/erly-node-blocking/src/events.rs` line 71): `pub fn
  node_down_reason_term(reason: &NodeDownCause) -> Term` is exported.
- Severity: **drift**
- Resolution: add to the scope doc's public surface, or reclassify
  as `pub(crate)` if it is not intentionally public API. The function
  converts a `NodeDownCause` into its OTP-wire-shape term
  representation; if it is consumed only internally, `pub(crate)` is
  the right fix.

**Finding 13: `start_no_epmd` / `connect_at_addr` / `is_local_pid`
  / `is_process_alive` / `spawn_local` / `spawn_local_named`
  / `monitor_named` / `start_process_info_blocking` present in code
  but absent from the Scope section's `impl Node` block**

- Scope doc (Public surface block): the `impl Node { }` block in the
  Scope section ends at `pub fn shutdown(self)`. The following
  methods exist in code but are not listed there:
  - `Node::start_no_epmd` (line 367)
  - `Node::is_local_pid` (line 524)
  - `Node::is_process_alive` (line 541)
  - `Node::spawn_local` (line 601)
  - `Node::spawn_local_named` (line 626)
  - `Node::connect_at_addr` (line 1798)
  - `Node::monitor_named` (line 748)
  - `Node::start_process_info_blocking` (line 1955)
  - `Node::demonitor` (line 762)
- Scope doc mentions `start_no_epmd`, `connect_at_addr`,
  `spawn_local`, and `spawn_local_named` in prose sections later
  in the document, confirming they are intentional scope items. The
  absence from the formal `impl Node {}` block is a maintenance gap.
- Severity: **drift** (scope doc surface block is incomplete)
- Resolution: add the missing methods to the `impl Node { }` block
  in the Scope section, at minimum with their signatures. The scope
  doc's own prose (design notes, test strategy) already references
  most of these as v0.1 scope items.

### erly-node-tokio

**Finding 14: Status `anticipated` contradicts a fully-implemented
  non-stub codebase**

- Scope doc (`docs/crates/erly-node-tokio.md` line 3): `**Status**:
  anticipated (Wave 6 of the concurrency buildout)`.
- Code: the crate has 16 non-trivial source files including `node.rs`
  (800+ lines), `core.rs`, `links.rs`, `mailbox.rs`, and a complete
  `NodeSubstrate` impl. All v0.1 scope items listed in the scope doc
  are implemented: `Node::new`, `Node::start`, `Node::start_no_epmd`,
  `Node::connect_to`, `Node::connect_to_addr`, `Node::local_pid`,
  `Node::local_ref`, `Node::is_local_pid`, `Node::is_process_alive`,
  name registry, mailbox subscribe, `Node::spawn_local`,
  `Node::spawn_local_named`, `Node::send`, `Node::reply_gen_call`,
  inbound exit-signal routing (all six Exit and MonitorPExit opcodes),
  inbound `LINK` / `UNLINK_ID`, inbound `MONITOR_P` / `DEMONITOR_P`,
  outbound EXIT on local pid death, `Node::take_pending_events`,
  `Node::peers` / `Node::peer_count`, `enable_outbound_capture` /
  `drain_captured_outbound`, `Node::listen_addr`, `Node::substrate`,
  `Node::reply_spawn_request`, `Node::link` / `Node::unlink`,
  `Node::terminate_local`, `NodePeerHandle`, `AsyncMailbox`.
  Deferred items (outbound link/monitor wire-send, alias-targeted
  signal delivery, local-name monitor DOWN on exit, backpressure
  mailbox policy, mailbox-slot cleanup) are present in the scope doc
  as explicit deferred entries, suggesting the doc was written
  alongside or after the buildout.
- Per periodic-audit.md axis 10: a crate at `Status: anticipated`
  with a non-stub `src/` is the actual flip target.
- Severity: **blocker** (Status claim is incorrect; `anticipated`
  means "no real src/"; the crate is clearly in-progress toward
  ready)
- Resolution: set Status to `in-progress` (or `ready (v0.1)` if a
  readiness walk confirms all DoD items are met). Run the ADR 0005
  release-readiness checklist before flipping to `ready`. At
  minimum the status must be corrected to `in-progress`; the DoD
  section is present and should be walked before any `ready` flip.

### erly-otp-harness

No drifts found. The scope doc accurately reflects the implemented
surface: `OtpFixture`, `OtpNodeSpec`, `EpmdGuard`, `free_port`,
toolchain helpers, `poll_until`, `try_with_retry`,
`retry_until_threshold`, `CompileAndLoadError`, `SentinelStep`,
and all shipped MockAdapter modes (1-4, 6 marked shipped; 5 and 7-8
still pending). The `mock_async` module with `MockAsyncAdapter`
matches the scope doc's `mock_async` section. The OtpFixture
extensions (companion library, TLS, cluster, coverage support, eval)
are all marked shipped with partial-strikethrough notation.
Modes 5 and 8 being genuinely pending is confirmed by absence in
`crates/erly-otp-harness/src/`. Status `ready` is appropriate.

## Summary

- Crates clean: 5 (erly-symbols, erly-beam-format, erly-erldist-tokio,
  erly-rpc-blocking, erly-rpc-tokio, erly-otp-harness)
  [correction: 6 clean]
- Crates with drift: 6 (erly-etf, erly-erldist, erly-erldist-blocking,
  erly-rpc, erly-node-blocking, erly-node-tokio)
- Total drifts: 14
  - blockers: 3 (Finding 9: `subscribe` return type; Finding 11:
    `connect` return type; Finding 14: `erly-node-tokio` Status
    `anticipated` vs fully-implemented codebase)
  - drift: 8 (Findings 1, 2, 3, 4, 7, 8, 12, 13)
  - cosmetic: 3 (Findings 5, 6, 10)

Crate clean count correction: erly-symbols, erly-beam-format,
erly-erldist-tokio, erly-rpc-blocking, erly-rpc-tokio, erly-otp-harness
= 6 clean.

## Out-of-scope observations

- The `erly-node-blocking` scope doc uses `Reference` and `Ref`
  interchangeably throughout (not just in the surface block). A
  single normalisation pass would improve readability.
- `erly-rpc-tokio` deferred DoD checkboxes (multi-pending stress test,
  backpressure test) depend on `erly-otp-harness` gaining a multi-slot
  async mock and a yielding-send mock. These are the harness's pending
  modes 5 and the async variant of slow-drain -- worth tracking as a
  single cross-crate unlock.
- `erly-node-blocking` Open Q3 (`run_handshake_in_memory` for
  `AllowSimultaneous`) was blocked on `Connection::establish` being
  exposed; that constructor is now public. Whether the in-memory TCP
  pair was actually replaced with a direct `establish` call is not
  verified by this audit (would require reading the acceptor
  handshake path -- out of axis-1 scope).
- The `erly-erldist` scope doc body is very long (1717 lines). Several
  "resolved" open questions remain in the Open questions section
  rather than being removed per the stated convention ("Resolved
  questions are removed rather than kept for history"). Open Q1
  (initiator-side `peer_creation`) has a "(resolved as redundant;
  removal scheduled)" note; Q4 (`HealthCheckMismatch`) has a
  "*Resolved (ref matching added)*" note; Q10 ends with "This is a
  terminal answer, not a deferral pending effort." These should be
  removed in a cleanup pass consistent with the "Resolved questions
  are removed" convention to reduce reader cognitive load.

## Suggested next chunks

1. **Fix blockers first (erly-node-blocking Findings 9 and 11).**
   Update `subscribe` and `connect` signatures in the Scope section
   surface block. Single-file scope-doc edit, no code change. Low
   risk, high value for any reader using the scope doc as API
   reference.

2. **erly-node-tokio Status flip (Finding 14).** Walk the ADR 0005
   release-readiness checklist against the crate. If DoD items pass,
   flip Status to `ready (v0.1)` and sync the roadmap row. If gaps
   are found, flip to `in-progress` and record what remains.

3. **erly-node-blocking impl-block completeness (Finding 13).**
   Add the 9 missing method signatures to the `impl Node { }` block
   in the Scope section. Signatures can be copied from the code;
   no design decision required.

4. **erly-erldist deferred-already-shipped cleanup (Findings 3 and
   4).** Close Open Q2 (`into_connection_with_remainder`) with a
   "Resolved" note; add `Connection::establish` to the Entry points
   section. Bundle with erly-erldist-blocking Q3 closure (Finding 5).

5. **erly-etf and erly-rpc surface-doc gaps (Findings 1, 2, 7, 8).**
   Add `TermDescription::AtomCacheRef`, `term_to_i64`, `RpcEnvelope`,
   and `is_badrpc` to their respective scope doc Scope sections.
   Straightforward additive edits; no code change.

6. **erly-node-blocking `node_down_reason_term` visibility decision
   (Finding 12).** Determine if the function is intentionally public
   API or should be `pub(crate)`. If intentionally public, add to
   scope doc. If not, tighten visibility in code.

7. **erly-erldist resolved-Open-Q cleanup.** Remove or mark-resolved
   Open questions 1, 4, and 10 (the three with explicit "resolved"
   notes) to reduce the doc's length and align with the "Resolved
   questions are removed" convention.
