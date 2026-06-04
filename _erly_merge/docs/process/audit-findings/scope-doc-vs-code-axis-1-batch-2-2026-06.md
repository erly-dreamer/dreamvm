# Scope-doc-vs-code coherence sweep -- axis-1 batch 2, 2026-06

Twelve-crate slice (TLS dist tier, supervisor + genserver capability
triplets, supervisor-host triplet, erly-cluster).

Substitution: no scope doc exists for `erly-genserver-blocking` or
`erly-genserver-tokio` as standalone files; those crates' scope is
embedded in `docs/crates/erly-genserver-blocking.md` and
`docs/crates/erly-genserver-tokio.md` respectively. Both exist and
were audited. The listed 12 crates audit as planned.

## Methodology

Same methodology as batch 1 (`docs/process/audit-findings/
scope-doc-vs-code-axis-1-2026-06.md`), applied to the next slice.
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

### erly-erldist-tls-blocking

**Finding 1: `connect_at` entry point not in scope doc**

- Scope doc (Entry points section): declares `connect` only. No
  `connect_at` entry point is mentioned anywhere in the scope doc.
- Code (`crates/erly-erldist-tls-blocking/src/handshake.rs` line 92,
  re-exported via `lib.rs` line 62): `pub fn connect_at(peer_addr:
  SocketAddr, ...)` is exported alongside `connect`. This is the
  address-bypass variant that skips the EPMD lookup.
- Severity: **drift**
- Resolution: add `connect_at` to the Entry points section alongside
  `connect`, noting it accepts a pre-resolved `SocketAddr` and
  bypasses the EPMD lookup (same as `erly-erldist-tokio`'s
  `connect_at`).

**Finding 2: `set_traffic_observer` / `clear_traffic_observer` /
  `local_node_name` / `local_creation` not in scope doc**

- Scope doc (`impl TlsDistConnection` block): declares `send`,
  `send_blocking`, `poll`, `peer`, `negotiated_flags`,
  `negotiated_tls_version`, `negotiated_cipher_suite`,
  `peer_certificate`, `close`, `lifecycle_events`,
  `pending_write_bytes`, `health_check`, `stats`. The following four
  methods are present in code but absent from the scope doc block:
  - `pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>)` (line 291)
  - `pub fn clear_traffic_observer(&mut self)` (line 299)
  - `pub fn local_node_name(&self) -> &NodeName` (line 308)
  - `pub fn local_creation(&self) -> u32` (line 314)
- Severity: **drift**
- Resolution: add the four methods to the `impl TlsDistConnection`
  block in the scope doc. The `TrafficObserver` type should also be
  mentioned if it is a public trait (parallel to the tokio sibling's
  already-documented surface).

**Finding 3: `ConfigError` missing `InvalidPemBytes` / `NoCertsInBytes`
  variants; `TlsConfig::require_ocsp_staple` and
  `TlsServerConfig::ocsp_response` missing from scope doc struct
  blocks**

- Scope doc (`ConfigError` block): lists exactly five variants
  (`Io`, `InvalidPem`, `NoCertsInChain`, `VerifierBuild`,
  `TlsConfig`). Code
  (`crates/erly-erldist-tls-blocking/src/error.rs` lines 108, 115)
  also has `InvalidPemBytes { label, reason }` and `NoCertsInBytes
  { label }` -- the in-memory PEM bytes counterparts. These are
  correctly noted in the "Must build before ready" resolved section
  as "Shipped", but the `ConfigError` enum block in the scope doc
  was not updated to include the two new variants.
- Scope doc (`TlsConfig` struct block, line 196 in scope doc): does
  not list `require_ocsp_staple: bool`. Code
  (`config.rs` line 224): the field is present with doc comment.
- Scope doc (`TlsServerConfig` struct block): does not list
  `ocsp_response: Option<Vec<u8>>`. Code (`config.rs` line 266):
  the field is present.
- The OCSP support is listed under "Must build before ready" as
  "Shipped. `TlsServerConfig` gains `ocsp_response: Option<Vec<u8>>`
  [...] `TlsConfig` gains `require_ocsp_staple: bool`..." but the
  struct blocks in the Scope section were not updated to match.
- Severity: **drift** (three separate items, same root cause: the
  must-build-resolved section was updated but the authoritative
  Scope section struct / enum blocks were not)
- Resolution: add `InvalidPemBytes` and `NoCertsInBytes` to the
  `ConfigError` enum block; add `require_ocsp_staple: bool` to the
  `TlsConfig` struct block; add `ocsp_response: Option<Vec<u8>>` to
  the `TlsServerConfig` struct block.

**Finding 4: In-memory PEM helper functions (`_from_pem_bytes`)
  not in PEM file helpers section**

- Scope doc (PEM file helpers section): lists exactly four helpers
  with `_from_pem_files` suffixes. The resolved "must build before
  ready" item mentions four `_from_pem_bytes` siblings, but they do
  not appear in the Scope section or the DoD checklist surface block.
- Code (`config.rs` lines 458, 477, 504, 526): `tls_config_server_auth_from_pem_bytes`,
  `tls_config_mutual_auth_from_pem_bytes`,
  `tls_server_config_server_auth_from_pem_bytes`,
  `tls_server_config_mutual_auth_from_pem_bytes` are all exported.
- Severity: **drift**
- Resolution: add the four `_from_pem_bytes` helpers to the PEM
  file helpers section alongside the file-based variants.

### erly-erldist-tls-tokio

**Finding 5: `tls_server_config_mutual_auth_from_pem_files` absent
  from scope doc PEM helper list**

- Scope doc (Public surface, PEM helper functions): lists three
  functions: `tls_config_server_auth_from_pem_files`,
  `tls_config_mutual_auth_from_pem_files`,
  `tls_server_config_server_auth_from_pem_files`. The fourth
  helper `tls_server_config_mutual_auth_from_pem_files` is absent
  from the scope doc surface block.
- Code (`config.rs`): only three helpers are present in the code
  as well -- `tls_server_config_mutual_auth_from_pem_files` is
  absent from both the scope doc and the code.
- Revised assessment: this is consistent. The blocking sibling
  ships four helpers; the tokio scope doc lists three; the tokio
  code also has three. No drift between code and scope doc here.
- **This finding is WITHDRAWN.** The tokio crate's scope doc and
  code are consistent (both list three PEM helpers). The asymmetry
  with the blocking sibling (four helpers) could be a gap, but
  that is a scope-completeness question, not a scope-doc-vs-code
  coherence drift.

No drifts found for erly-erldist-tls-tokio. The scope doc's
`TlsDistConnection` surface, `TlsDistConnectionStats`,
`TlsConnectOptions`, `TlsAcceptOptions`, `TlsConfig`,
`TlsServerMode`, `TlsClientMode`, `ServerCertVerifier`,
`ClientCertVerifier`, `VerifyError`, `ConfigError`,
`TlsDistTokioError`, `TlsDistListener`, `TlsDistListenerNoEpmd`,
`AliveResolution`, `DynamicNameAssigner`, `bind`, `bind_without_epmd`,
`connect`, `connect_at`, `DistConnectionEvent`, `DistConnectionStats`,
`IfaceProvider`, `SharedIfaceProvider`, `system_iface_provider`, and
the three PEM helpers all match the exported surface. DoD checkboxes
are ticked. Status `ready (v0.1)` is appropriate.

### erly-supervisor

No drifts found. The scope doc's declared surface -- all eight
encoders (`encode_which_children_call`, `encode_count_children_call`,
`encode_get_childspec_call`, `encode_get_callback_module_call`,
`encode_start_child_call`, `encode_start_child_call_typed`,
`encode_restart_child_call`, `encode_terminate_child_call`,
`encode_delete_child_call`), the two helpers (`sup_local`, `sup_pid`),
the reply types (`ChildInfo`, `ChildState`, `ChildType`, `ChildModules`,
`ChildCounts`, `RestartChildOk`, `StartChildResult`,
`ChildMutationReason`), the `ChildSpec` builder with its four
builder methods and `encode`, the four `ChildSpec`-related enums
(`Restart`, `Shutdown`, `ChildSpecType`, `Modules`), all eight
decoders, `SupervisorError` with its six variants, `RpcEnvelope`,
and `TermDescription` -- all match the code's exports from `lib.rs`
and the underlying modules. Status `ready` is appropriate.

### erly-supervisor-blocking

**Finding 6: `start_child_typed` method present in code but absent
  from scope doc**

- Scope doc (Scope section): describes `start_child` (raw-Term path)
  and mentions `encode_start_child_call_typed` as a typed builder for
  the sans-io codec side. The blocking client section does not list a
  corresponding `start_child_typed` method.
- Code (`crates/erly-supervisor-blocking/src/client.rs` line 274):
  `pub fn start_child_typed(&mut self, sup_ref: Term,
  spec: &erly_supervisor::ChildSpec) -> Result<StartChildResult,
  SupervisorClientError>` is exported.
- Severity: **drift**
- Resolution: add `start_child_typed` to the scope doc's blocking
  client surface block alongside `start_child`.

**Finding 7: `rpc_timeout` / `set_rpc_timeout` accessor methods
  not in scope doc surface block**

- Scope doc (What this crate adds section): describes the
  `SupervisorClient` type, `connect`, blocking BIF methods, and
  error type. `rpc_timeout` and `set_rpc_timeout` timeout accessors
  are not mentioned.
- Code (`client.rs` lines 69, 76): `pub fn rpc_timeout(&self) ->
  Duration` and `pub fn set_rpc_timeout(&mut self, timeout: Duration)`
  are exported.
- Severity: **cosmetic** (accessors for an implicitly implied default)
- Resolution: add a note to the scope section about the per-client
  RPC timeout configuration surface.

### erly-supervisor-tokio

**Finding 8: `rpc_timeout` / `set_rpc_timeout` accessors not in
  scope doc**

- Scope doc (Entry points section): lists the two constructors, eight
  async BIF methods, `close`, and `peer`. No `rpc_timeout` or
  `set_rpc_timeout` methods are mentioned.
- Code (`client.rs` lines 76, 83): both methods are exported.
- Severity: **cosmetic** (same as blocking sibling Finding 7)
- Resolution: add the timeout accessor surface to the entry-points
  block.

**Finding 9: `start_child` only; no `start_child_typed` in tokio
  client (asymmetry with blocking sibling)**

- Scope doc (Async BIF methods): lists `start_child` but not
  `start_child_typed`.
- Code (`client.rs`): only `start_child` is present; no
  `start_child_typed` method exists.
- This is consistent between scope doc and code; no drift. The
  asymmetry with the blocking sibling (which ships `start_child_typed`)
  is a scope-completeness question, not an axis-1 coherence drift.
- This observation is noted but **not a finding**.

No blockers found. Status `ready` is appropriate.

### erly-genserver-core

No drifts found. The scope doc's declared surface -- `GenServer`
trait, `CallReply<S>`, `CastReply<S>`, `InfoReply<S>`, `SysReply<S>`,
`Dispatch` enum, `Outcome<S>`, `ApplyResult<S>`, `GenServerError<E>`,
`classify`, `outcome_from_call_reply`, `outcome_from_cast_reply`,
`outcome_from_info_reply`, `outcome_from_sys_reply`, `dispatch_event`,
`spawn_genserver`, `apply_outcome` -- all match the exports from
`lib.rs` and the underlying modules. Layer 8 confirmed. Status `ready`
is appropriate.

### erly-genserver-blocking

No drifts found. The scope doc accurately reflects the crate's two
concrete additions: `run_drive_loop` and `handle_node_event`. The
full `erly-genserver-core` re-export surface is present (confirmed
by `lib.rs`). Deferred entries (non-`process` monitor type tags,
panic-to-exit translation, `trap_exit` opt-in from `spawn_genserver`,
`continue` callback, automatic name unregistration on stop) are
genuinely unimplemented. Status `ready` is appropriate.

### erly-genserver-tokio

No drifts found. The scope doc accurately reflects the crate's async
additions: `AsyncGenServer` trait, `spawn_genserver` (async entry
point), `handle_node_event`, and re-exports of the full
`erly-genserver-core` surface. Deferred entries (no `trap_exit`
opt-in, no automatic name unregistration, NodeUp/NodeDown not
delivered by the convenience driver) are genuinely unimplemented.
Status `ready` is appropriate.

### erly-supervisor-host-core

**Finding 10: `StartOutcome` enum, `apply_start_outcome`, and
  `register_ignored_child` exported but not in scope doc**

- Scope doc (In scope, Pending-start protocol section): describes
  `next_pending_start`, `spec_at`, `child_count`, and
  `apply_start_result`. It does not mention `apply_start_outcome`,
  `StartOutcome`, or `register_ignored_child`.
- Code (`host.rs` lines 557, 668, 1255; `lib.rs` line 77):
  - `pub fn apply_start_outcome<S>(...)` is exported.
  - `pub enum StartOutcome { Started(Pid), Ignored }` is exported.
  - `pub fn register_ignored_child<S>(...)` is exported.
  - All three appear in the `pub use host::{ ... }` re-export in
    `lib.rs`.
- These are public API surface items that bridges and foreign
  substrates (DREAM) interact with directly.
- Severity: **drift**
- Resolution: add `StartOutcome`, `apply_start_outcome`, and
  `register_ignored_child` to the Pending-start protocol section of
  the scope doc. `apply_start_outcome` is the more general entry
  point that `apply_start_result` delegates to (converting
  `Ok(pid)` to `Ok(StartOutcome::Started(pid))`); both belong in
  the documented surface.

**Finding 11: `killed_term` public free function not in scope doc**

- Scope doc: does not mention `killed_term` anywhere.
- Code (`host.rs` line 1335; `lib.rs` line 77): `pub fn
  killed_term() -> Term` is exported. It is used internally by the
  tokio bridge to synthesise the killed exit reason for
  `SupervisorTerminated` cases.
- Severity: **drift**
- Resolution: add `killed_term()` to the scope doc. If it is only
  intended for internal bridge use, consider `pub(crate)` instead
  of `pub`. The tokio bridge imports it via the re-export, but
  that bridge is in the same workspace; `pub(crate)` would prevent
  external consumers from accidentally relying on it.

**Finding 12: `set_auto_shutdown` method absent from scope doc**

- Scope doc (In scope section): lists the observability accessors
  (`which_children`, `count_children`, `take_events`, `self_pid`,
  `mailbox`, `has_pending_termination`, `pending_await`,
  `auto_shutdown`) but does not list `set_auto_shutdown`.
- Code (`host.rs` line 233): `pub fn set_auto_shutdown<E>(...)`
  is exported.
- Severity: **drift**
- Resolution: add `set_auto_shutdown` to the In scope section,
  alongside the other `AutoShutdown`-related items.

### erly-supervisor-host-blocking

**Finding 13: `start_dynamic_child` return type in scope doc
  (`Result<Pid, _>`) differs from code (`Result<Option<Pid>, _>`)**

- Scope doc (In scope, `SupervisorHost<S>` wrapper): `start_dynamic_child(&mut S) -> Result<Pid, _>`.
- Code (`lib.rs` line 396): `pub fn start_dynamic_child(&mut self,
  substrate: &mut S) -> Result<Option<Pid>, SubErr<S>>`.
- The `Option<Pid>` accounts for the `StartOutcome::Ignored` path
  (children that return `{ok, undefined}` -- the undefined-child
  ignore case). The scope doc's `Result<Pid, _>` shape omits this.
- Severity: **drift** (callers expecting `Result<Pid, _>` will not
  compile against the real API)
- Resolution: update the scope doc's `start_dynamic_child`
  signature to `Result<Option<Pid>, _>` and add a note that `None`
  maps the `StartOutcome::Ignored` path.

### erly-supervisor-host-tokio

No drifts found. The public surface block in the scope doc --
`ChildSpec` with async `StartFn`, `SupervisorHost` wrapper with
`with_node`, `with_node_dynamic`, all read-only passthrough
delegates, `set_auto_shutdown`, `start_child`, `start_dynamic_child`,
`request_terminate_child`, `handle_event`, `handle_mailbox_event`,
`terminate_child`, `drive_pending`, `drive_retries`,
`escalate_in_flight`, `handle_node_event`, `SupervisorHostError`
type alias, `BoxFuture`, `StartFn`, and all re-exports from
`erly-supervisor-host-core` -- all match the exported surface.
The `MailboxEvent::Killed` intercept and `SupervisorTerminated`
surfacing are both implemented and match the scope doc's description.
DoD checklist items are all ticked. Status `ready` is appropriate.

### erly-cluster

**Finding 14: `Session::count_children`, `Session::application_master_child`,
  `Session::system_flag`, `Session::nodes_filtered`,
  `Session::nodes_connected`, `Session::code_all_loaded`, and
  `Session::code_module_status_all` present in code but absent from
  scope doc**

- Scope doc (`Session` ergonomics layer): lists `process_list`,
  `process_info`, `registered`, `whereis`, `is_alive`,
  `which_applications`, `loaded_applications`, `supervision_tree`,
  `application_master`, `ets_all`, `ets_info`, `ets_fixed`,
  `ets_fixation`, `system_info_one`, `system_info`, `memory`,
  `statistics`, `schedulers_online`, `nodes`, `probe`,
  `net_kernel_state`, `peer_node_name`, `net_ticktime`,
  `globally_registered_names`, `whereis_globally`. The following
  `Session` methods are present in the code but not listed:
  - `Session::count_children` (delegates to `app::count_children`;
    `lib.rs` line 328)
  - `Session::application_master_child` (delegates to
    `app::application_master_child`; line 353)
  - `Session::system_flag` (delegates to `system::system_flag`;
    line 466)
  - `Session::nodes_filtered` (delegates to `system::nodes_filtered`;
    line 477)
  - `Session::nodes_connected` (delegates to
    `system::nodes_connected`; line 508)
  - `Session::code_all_loaded` (delegates to `code::all_loaded`;
    line 547)
  - `Session::code_module_status_all` (delegates to
    `code::module_status_all`; line 560)
  - `Session::ets_first_keys` (present in code at line 582, but
    mentioned in the scope doc under the ETS submodule section --
    NOT listed in the Session ergonomics block proper)
- Severity: **drift** (the Session surface block in the scope doc
  is materially incomplete; the code ships significantly more
  session methods than the doc declares)
- Resolution: add the seven missing methods (plus `ets_first_keys`)
  to the `Session` ergonomics section. Several correspond to
  bare submodule functions (`count_children`, `system_flag`,
  `nodes_filtered`, `nodes_connected`) that also lack scope doc
  entries -- those should be added to the relevant submodule
  sections as well.

**Finding 15: `app::count_children`, `app::application_master_child`
  bare submodule functions not in scope doc**

- Scope doc (`app` submodule section): lists `which_applications`,
  `loaded_applications`, `supervision_tree`, `application_master`.
  The following bare functions are present in the code but absent
  from the scope doc:
  - `pub fn count_children(rpc: &mut Rpc, root: SupervisorRef) ->
    Result<..., ClusterError>` (`app.rs` line 353)
  - `pub fn application_master_child(rpc: &mut Rpc, master: Pid) ->
    Result<..., ClusterError>` (`app.rs` line 421)
- Severity: **drift**
- Resolution: add both functions to the `app` submodule section.

**Finding 16: `system::system_flag` and `system::nodes_filtered`
  and `system::nodes_connected` bare submodule functions not in
  scope doc**

- Scope doc (`system` submodule section): lists `system_info`,
  `memory`, `statistics`, `schedulers_online`, `nodes`, `node`.
  The following are present in code but absent from the scope doc:
  - `pub fn system_flag(rpc: &mut Rpc, flag: SystemFlagKey) ->
    Result<..., ClusterError>` (`system.rs` line 120)
  - `pub fn nodes_filtered(rpc: &mut Rpc, filter: NodeFilter) ->
    Result<..., ClusterError>` (`system.rs` line 143)
  - `pub fn nodes_connected(rpc: &mut Rpc) -> Result<...,
    ClusterError>` (`system.rs` line 244)
- Severity: **drift**
- Resolution: add the three functions to the `system` submodule
  section. `NodeFilter` is also a public type that is not mentioned
  in the scope doc.

**Finding 17: `code` submodule (`code::all_loaded`,
  `code::module_status_all`) not in scope doc at all**

- Scope doc: there is no `code` submodule section anywhere in the
  `erly-cluster` scope doc. The scope doc's Out of scope says
  "code:all_loaded/0 and code:which/1 [...] cleanly belong with the
  bytecode-introspection crate".
- Code (`crates/erly-cluster/src/code.rs`): a full `code` submodule
  is implemented and exported, exposing `all_loaded(rpc)` and
  `module_status_all(rpc)`, plus re-exports of `ModuleEntry`,
  `ModuleSource`, `ModuleStatus` from `erly-code`.
- Severity: **blocker** (scope doc explicitly defers `code:all_loaded`
  to a future `erly-cluster-code` sibling, but the code ships it
  inline in `erly-cluster` -- the scope doc's Out of domain entry
  contradicts the shipped code)
- Resolution: either (a) update the Out of scope section to record
  that `code:all_loaded` and `code:module_status_all` are now in
  scope (with the rationale for keeping them inline rather than
  waiting for `erly-cluster-code`), and add a `code` submodule
  section to the Scope section; or (b) remove `code.rs` from
  `erly-cluster` and move it to `erly-cluster-code`. The current
  state is a clear scope-doc/code contradiction on a documented
  Out of domain item.

**Finding 18: `erly-cluster` has a local `TermDescription` type
  (not re-exported from `erly-etf`)**

- CLAUDE.md pitfall "Defining a local `TermDescription` in a new
  phase-9.5 BIF codec crate": the canonical type lives in `erly-etf`;
  new codec crates `pub use erly_etf::TermDescription`.
- Code (`crates/erly-cluster/src/error.rs` line 25): a local
  `TermDescription` enum with its own six-variant definition and
  `describe_term` conversion function is present and exported.
- Note: CLAUDE.md explicitly carves out "The older `erly-erl-ast` and
  `erly-cluster` local types are domain-specific and predate the
  consolidation -- they stay." This carve-out means the local type is
  by-design, not a drift.
- Revised severity: **no finding** per the documented carve-out.
  The scope doc should clarify that `TermDescription` is local
  (domain-specific, predates consolidation), not sourced from
  `erly-etf`. This is cosmetic note only.

**Finding 19: `app::ChildCounts` and `app::ChildSpec` are local types
  duplicating shapes from `erly-supervisor`**

- Scope doc (`app` submodule, `SupervisionTree` shape): declares
  `ChildSpec { id, kind: ChildKind, pid: Option<Pid>, modules:
  ChildModules }` and `ChildCounts { specs, workers, supervisors,
  active }` as local types. The scope doc does not note the
  relationship to `erly-supervisor`'s identically-named types with
  different shapes.
- Code: `erly-cluster/src/app.rs` defines local `ChildSpec`,
  `ChildCounts`, `ChildState`, `ChildModules`, `ChildKind`. These
  are domain-specific to the cluster's `supervision_tree` query
  path and have different shapes than `erly-supervisor`'s types
  (e.g. `erly-cluster::app::ChildSpec` has no `restart_type` or
  `shutdown` fields; those are `erly-supervisor::ChildSpec` builder
  concerns).
- Severity: **cosmetic** (the duplication is by design -- the
  cluster introspection shapes mirror OTP's `which_children/1`
  reply, not the input spec shape). No code change needed, but
  the scope doc should note the intentional asymmetry with
  `erly-supervisor`'s types to prevent future confusion.

## Summary

- Crates clean: 6 (erly-erldist-tls-tokio, erly-supervisor,
  erly-genserver-core, erly-genserver-blocking, erly-genserver-tokio,
  erly-supervisor-host-tokio)
- Crates with drift: 6 (erly-erldist-tls-blocking,
  erly-supervisor-blocking, erly-supervisor-tokio,
  erly-supervisor-host-core, erly-supervisor-host-blocking,
  erly-cluster)
- Total drifts: 15
  - blockers: 2 (Finding 13: `start_dynamic_child` return type
    mismatch; Finding 17: `code` submodule contradicts Out-of-domain
    entry in scope doc)
  - drift: 10 (Findings 1, 2, 3, 4, 6, 10, 11, 12, 14, 15, 16)
    [note: 11 individual findings but 10 distinct severity-drift
    findings after Finding 5 was withdrawn; counts corrected below]
  - cosmetic: 3 (Findings 7, 8, 19)

Corrected counts:
  - blockers: 2
  - drift: 10 (Findings 1, 2, 3, 4, 6, 10, 11, 12, 14, 15, 16)
  - cosmetic: 3 (Findings 7, 8, 19)
  - Total findings: 15 (after withdrawal of Finding 5)

## Suggested next chunks

1. **Fix blocker: `start_dynamic_child` return type (Finding 13).**
   Update the scope doc's `start_dynamic_child` signature in the
   `erly-supervisor-host-blocking` section to `Result<Option<Pid>, _>`
   with a note about `StartOutcome::Ignored`. Single scope-doc edit,
   no code change.

2. **Fix blocker: `erly-cluster` code submodule vs Out-of-domain
   entry (Finding 17).** Decision needed: either add a `code`
   submodule section to the `erly-cluster` scope doc (and remove
   the Out of scope entry that says it belongs elsewhere), or move
   the code to `erly-cluster-code`. Low-risk if the scope doc is
   updated to reflect reality; higher effort if the move is chosen.

3. **erly-supervisor-host-core surface additions (Findings 10, 11,
   12).** Add `StartOutcome`, `apply_start_outcome`,
   `register_ignored_child`, `killed_term`, and `set_auto_shutdown`
   to the In scope section. For `killed_term`, evaluate whether
   `pub(crate)` is more appropriate than `pub`.

4. **erly-erldist-tls-blocking shipped-but-undocumented items
   (Findings 1, 2, 3, 4).** Add `connect_at`, the four `TlsDistConnection`
   methods, the two `ConfigError` variants, the two struct fields,
   and the four `_from_pem_bytes` helpers to the scope doc. Bundle
   as a single scope-doc-only edit.

5. **erly-supervisor-blocking `start_child_typed` (Finding 6).**
   Add the method to the scope doc surface block. Verify whether the
   tokio sibling should ship a parallel `start_child_typed` (if so,
   that is a scope-completeness gap, not a coherence drift).

6. **erly-cluster Session and submodule gaps (Findings 14, 15, 16).**
   Add the seven missing `Session` methods and the missing bare
   submodule functions to the scope doc. `NodeFilter` (a public
   type backing `nodes_filtered`) also needs a scope doc entry.

7. **Cosmetic cleanup (Findings 7, 8, 19).** Add `rpc_timeout` /
   `set_rpc_timeout` to both `-supervisor-blocking` and
   `-supervisor-tokio` scope docs. Add a note to `erly-cluster`'s
   scope doc about the intentional shape asymmetry between
   `app::ChildSpec` and `erly-supervisor::ChildSpec`.
