# erly backlog

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. That is
  the source of truth and where an agent working the crate will find it
  in context. This doc carries a one-line **survey pointer** per such
  item so there is a single place to triage "what is queued," without
  duplicating the detail (and letting it drift).
- **Cross-cutting work** (no single scope-doc home) lives here in full.
- **Genuine open questions** (undecided, not yet committed work) stay in
  `plan.md` *Open questions*; this doc is decided-not-done only.

Grooming rides `docs/process/periodic-audit.md` (the backlog-hygiene
axis): close done, delete stale, promote ripe, and force the question on
anything parked N audits running with no movement and no trigger -- it is
either out-of-domain-permanent or it gets scheduled. Closed entries are
removed entirely; git log carries the history.

## Cross-cutting work

### dreamvm-driven (cross-repo)

Items surfaced from the dreamvm workspace docs (`docs/decisions/0035-pluggable-distribution-transport.md`,
`docs/process/backlog.md` "Erly consumption", `docs/perf/experiments/dist-io-uring.md`,
`docs/design/remaining-perf-rigs.md`). Each is implemented erly-first
then consumed dreamvm-side; see the per-crate scope-doc Deferred
entries for implementation detail. ("ADR 0035" below refers to
dreamvm's ADR numbering, which collides with this repo's ADR 0035
(inbound spawn-request seam); the two are unrelated decisions.)

- **`erly-node-{blocking,tokio}` do not auto-reply `badopt` to a bad
  spawn request.** `erly-erldist` no longer fails the whole
  control-message decode on spawn `Opts` shapes OTP accepts: an improper
  or non-list list, a map-valued `{max_heap_size,_}`, and a non-atom
  `{priority,_}` used to surface as `BadFraming` and kill a connection
  OTP keeps alive. The improper tail now reaches
  `SpawnOpts::improper_tail` and `SpawnOption::GroupLeader` (an option
  OTP does not have) is gone.

  What remains: both node crates still surface `NodeEvent::SpawnRequest`
  to the host for a request OTP would refuse outright. OTP's receiver
  answers `spawn_reply` with `badopt`, keeps the connection, and never
  surfaces the request at all. Today's behaviour is strictly better than
  the connection death it replaced, so this is a parity gap rather than a
  regression -- but full parity wants the node to refuse before the host
  ever sees it. Needs its own design and tests in BOTH node crates, which
  is why it was not folded into the codec change.

  Verified against OTP-29.0.2: `erts_parse_spawn_opts`
  (`erts/emulator/beam/erl_process.c:12222-12434`) returns only `0`,
  `-1`, or `1`; `dist.c:2930-2935` folds every non-zero into `am_badopt`,
  so its `if (opts_error > 1) goto invalid_message` guard is dead code and
  an improper `Opts` never kills a connection. `invalid_message` is
  reserved for structural faults (control-tuple arity, non-external
  ref/pid, malformed MFA).

  NOTE: no preflight has been run on this shape in either repo -- the
  session that landed it ended at its token budget. `cargo check
  --workspace --all-targets` and `just gate` passed; nothing else.

- **dreamvm ADR 0035 (pluggable transport trait).** Shipped.
  `DistConnection<S = TcpStream>` and `TlsDistConnection<S =
  TcpStream>` parameterise over `S: AsyncRead + AsyncWrite + Unpin +
  Send`. Plain TCP remains the default instantiation; an in-memory
  `tokio::io::DuplexStream` is interchangeable as `S`. The
  `tests/in_memory_transport.rs` proof-of-concept drives a
  `DistConnection<DuplexStream>` pair end-to-end through a duplex
  pipe (no TCP, no EPMD, no listener), exercising the handshake +
  one round-trip `RegSend` in both directions. dreamvm consumes
  erly-side next: flips its ADR 0035 from Proposed to Accepted and
  collapses its `DistTransport` enum to one generic parameter.

- **`erly-rpc-tokio::AsyncClient` erpc surface.** Shipped.
  `AsyncClient::erpc_call(_with_options)` / `erpc_cast` (and
  matching `DriverCmd::IssueErpcCall` / `IssueErpcCast` arms)
  delegate to the codec's existing `Rpc::erpc_call` /
  `Rpc::erpc_cast`. A new `DriveError::SpawnNotNegotiated { label }`
  variant surfaces when the caller's `Rpc` was built with
  `spawn_negotiated = false`; downstream wrapper clients that do
  not surface an erpc-typed method map the variant to their existing
  `DriverGone` shape (none of them route through erpc today, so the
  mapping is unreachable from their public surface). The
  dreamvm-side consumer (the `dist_storm` rig) now has the erpc
  entry point and can drive a DREAM daemon responder directly
  rather than falling back to a C-BEAM `erl` baseline. Detail:
  `docs/crates/erly-rpc-tokio.md`.

- **`net_kernel:dflag_unicode_io/1`.** Shipped.
  `encode_dflag_unicode_io_call` / `parse_dflag_unicode_io_reply`
  in `erly-net-kernel` plus thin wrappers on the `-blocking` and
  `-tokio` siblings. Detail: `docs/crates/erly-net-kernel.md`.

- **io_uring socket backend for `erly-erldist-tokio`.** Measured
  and declined; see ADR 0037, as amended by ADR 0038. The proposal
  was to collapse the per-round-trip read+write syscall pair behind
  a Linux-only, default-off feature, gated by the >=20% criterion
  in dreamvm's ADR 0009. The measurement came first, and it says
  the residual is not syscalls.
  `crates/erly-erldist-tokio/benches/dist_rtt.rs` decomposes a
  small-message round trip against a codec floor (duplex pipe), a
  kernel floor (blocking `std::net`), and the same async bytes
  under four driver placements: ~1.6 us codec, ~1.8 us kernel, and
  a syscall-entry share a ring could actually reach of **1.6-1.8%**
  -- two syscall transitions at a measured 45 ns each against a
  5.2-5.8 us round trip, a factor of ten under the bar. That
  margin is what carries the decline. Both implementation routes
  break the `AsyncRead + AsyncWrite` transport seam as well
  (`tokio-uring` is ownership-passing by necessity and needs its
  own runtime, last released May 2024; the low-level `io-uring`
  bindings put the unsafe here, where a mid-read drop of `poll`
  would let the kernel write into freed memory), but that leg is
  contingent on the 2026 ecosystem and on a policy an ADR could
  scope an exception to, where the margin is not.
  Reopening needs a workload whose codec and
  scheduler shares are small and whose syscall share is large;
  bulk large-frame transfer is the plausible candidate and is not
  this workload.

- **`erly-erldist-tokio-local` current-thread sibling.** Measured
  and declined as a performance item; see ADR 0038. ADR 0037 had
  promoted it on a measured 54-63% payoff. That number was the
  cost of driving the connection from `Runtime::block_on` on a
  multi-thread runtime -- which polls the future on the calling
  thread, not a worker, so every readiness event is a cross-thread
  handoff. The identical future `tokio::spawn`ed on the identical
  runtime is 58.8% faster with zero parks, which leaves the
  current-thread runtime worth ~10% on loopback, ~18% over a veth
  pair, and under 1% once netem adds wire latency. A caller who
  wants a current-thread runtime does not need the crate for it
  either: `DistConnection<S>` bounds the stream, not the future,
  and drives unchanged under `Builder::new_current_thread()`. The
  crate is now gated on a caller with a genuinely non-`Send`
  stream or non-`Send` surrounding state; `LocalAsyncAdapter`
  stays in `erly-erldist` for that day. What the investigation
  produced instead is guidance, in the crate's Runtime stance:
  spawn the driver, never `block_on` it.

### Other cross-cutting

- **Version-stamp and peer-matrix tooling.** The OTP 29.0.1 -> 29.0.5 /
  Elixir 1.20.2 -> 1.20.3 / Gleam 1.16.0 -> 1.18.1 bumps exposed that
  the pinned version is repeated in dozens of structural places and that
  a stale `PINNED_ERTS_VERSION` (dreamvm) silently caused an apparent
  io_lib divergence. The design is decided in ADR 0039 and
  `docs/design/version-stamp-and-matrix.md`: two-tier validation
  (committed canonical oracles per ADR 0008 as the gate; a deferred
  live-differential matrix tier for peers), with `otp-matrix.toml` as
  the single version manifest. Landed so far: the
  `pinned_version_drift` test and the `~ts` oracle-capture standard
  (both dreamvm), the bincode `BTreeMap`/`im`/`bimap` equivalence test
  (erly-gleam-cache), `cargo xtask check-version-stamps` in both repos
  (canonical-vs-mise + oracle-provenance agreement, wired into both
  default preflights), and `[canonical]` covering all three tools
  (erlang/elixir/gleam). Remaining, in rough value order:
  (a) `cargo xtask regen-canonical` -- one orchestrated command (prime
  epmd/`mix local.rebar`/Hex -> fixtures -> all oracles -> r4/messaging
  escripts), so a bump is edit-pin + one command + review;
  (b) `cargo xtask check-gleam-schema` -- walk gleam-core's
  `ModuleInterface` closure and assert erly's mirror has field/variant
  parity (catches missed types like `Warning`/`Names` at gate time);
  (c) migrate erly's oracle provenance from the `# OTP (mise-pinned
  canonical): X` comment to a structured `otp_version` field so the
  consistency check is structural, not pattern-based;
  (d) the deferred matrix tier (`cargo xtask verify-matrix` live
  differential + a known-differences mechanism for legitimate
  cross-version behaviour), to be built when supporting older
  OTP/Elixir/Gleam becomes a real requirement.
- **erly-crashdump parser does not handle OTP 29.0.5's taints field.**
  Surfaced by `cargo xtask regen-canonical` against 29.0.5: the crashdump
  fixture's `taints` field parses as `""` where the oracle records
  `"(none)"`. The crashdump oracle + fixtures are held at 29.0.1 data
  until the parser is updated; the 29.0.5 crashdump format is otherwise
  compatible.

- **`erly-erldist-tls-tokio` API parity fills (from the dreamvm
  audit).** Two additive helpers the plaintext dist tier already
  has but the TLS tier lacks, forcing dreamvm to hand-roll around
  the gap. Neither is an erly bug -- both are missing convenience
  surface on an existing crate. (a) A server-side
  mutual-auth-from-PEM config helper (`erly-erldist-tls-tokio`
  ships the *client*-side PEM helpers as public API already; the
  server-side one is missing -- dreamvm's `tls_config.rs` comment
  calling the client helpers "private/unreachable" is stale). (b)
  Native `poll_with_timeout` / `accept_with_timeout` on the
  TLS-dist types, matching the methods the plaintext types already
  expose (dreamvm races erly's poll against a tokio timeout only
  because these are absent). Additive public surface -> each needs
  scope-doc sync + tests in the same chunk; sequence with the
  `erly-erldist-tls-blocking` analogue where it applies. New-crate
  extraction candidates from the same audit are in the roadmap's
  *dreamvm-convergence candidates* subsection.

- **BIF codec mutation gap.** Several codec crates defer in-domain
  mutation BIFs to hypothetical `-control` sibling crates that do
  not exist, are not in the roadmap, and have no scope docs. The
  `erly-supervisor` codec ships `start_child` / `terminate_child`
  / `delete_child` / `restart_child`; `erly-sys` ships `suspend`
  / `resume`; `erly-system-info` ships `system_flag`;
  `erly-persistent-term` ships `put` / `erase`. These are the
  precedent.

  Closed so far in this arc (codec + `-blocking` + `-tokio` clients +
  oracle + scope-doc sync each):
  - `erly-persistent-term` (`put/2`, `erase/1`) -- 14 oracle scenarios.
    First crate closed; the template for the rest.
  - `erly-pg` (`join/3`, `leave/3`) -- 12 oracle scenarios; added the
    `LeaveOutcome` type for `ok | not_joined`; documented the
    `ensure_local` node-local-pid requirement. Also closed the
    `TermDescription` re-export hole in `erly-pg-tokio`.
  - `erly-process-info` (`process_flag/3`) -- 16 oracle scenarios.
    Split decision: shipped `process_flag/3` (`save_calls`, peer-local
    pid, `ensure_local` shape) and **reclassified `process_flag/2` as
    out-of-domain** -- it takes no `Pid` and mutates the calling process,
    which over `rpc:call` is the ephemeral one-shot `rex` worker torn
    down microseconds later (rpc.erl spawns a fresh process per call).
    A backlog correction, not just a fill.
  - `erly-global` (`register_name/2`, `unregister_name/1`,
    `re_register_name/2`, `set_lock/1,2`, `del_lock/1,2`) -- 12 oracle
    scenarios; added the `LockId` type for the `{ResourceId,
    LockRequesterId}` tuple. The `set_lock`/`del_lock` "out of domain"
    claim was wrong (same codec shape) -- now shipped. Also closed a
    pre-existing hole: `erly-global-tokio` re-exported *none* of the
    codec surface. Still deferred (real blockers): `register_name/3` /
    `re_register_name/3` (caller `Resolve` fun cannot cross the dist
    wire), `register_name_external` / `unregister_name_external` (undoc'd
    C-node API, non-BEAM peer -- out of domain).
  - `erly-net-kernel` (`set_net_ticktime/1,2`, `allow/1`) -- 16 oracle
    scenarios; added `NetTicktimeChange` (Unchanged/ChangeInitiated/
    OngoingChangeTo/Ignored, modeling OTP's discard-caller-T-and-echo-
    in-progress-target behavior) and `AllowOutcome`. Deferred with real
    blockers: `connect_node`/`disconnect` (needs a real second node),
    `start`/`stop` (self-defeating over dist / trivial-error-only
    oracle), `setopts` (see new item below). Replaces the row's prior
    "no engineering blocker" claim.
  - `erly-sys` (`terminate/2`, `no_debug/1`, `change_code/4`,
    `remove/2`) -- codec + `-blocking` only (see the `erly-sys-tokio`
    item below). Added `SysError::ChangeCodeFailed { reason: Box<Term> }`
    (open reason -- `system_code_change/4` can return any term).
    Deferred (fun-blocked, same as global's Resolve fun):
    `replace_state/2,3` and `install/2,3` (both require a `StateFun` /
    `dbg_fun()` in every clause). Oracle stays deferred under the
    existing erly-sys write-BIF fixture-framework gap (extended to cover
    the new mutations). Corrects the row's "no consumer profile" claim.

  - `erly-app-runtime` (`load/1`, `unload/1`, `start/1,2`,
    `ensure_started/1,2`, `stop/1`, `ensure_all_started/1,2,3`,
    `permit/2`, `set_env/1..4`, `unset_env/2,3`) -- 27 oracle scenarios
    (state-machine sequence through the real `sasl` app). Added
    `RestartType`/`StartMode`/`AppsArg`/`SetEnvOpts`/`AppEnv` types and
    `MutationFailed`/`EnsureAllStartedFailed` errors. Deferred (real
    blockers): `load/1` raw `AppSpec` tuple (would need `erly-app-resource`
    cross-crate dep, disproportionate), `load/2` distributed-`Nodes` form
    + `takeover/2` (legacy `dist_ac` subsystem; belongs-here-vs-cluster is
    an unresolved architecture question, not a shape to guess). Codec-vs-
    `erly-app-control` boundary documented (mutations stay in the codec;
    the future host is a NodeSubstrate participant, not a remote codec).
  - `erly-code` (18 path + load BIFs: `add_path`/`add_patha`/`add_pathz`
    `/1,2`, `del_path/1`, `set_path/1,2`, `replace_path/2,3`,
    `load_file/1`, `load_abs/1,2`, `load_binary/3`, `ensure_loaded/1`,
    `ensure_modules_loaded/1`, `delete/1`) -- 24 oracle scenarios; 10 new
    types. No deferrals. Two discipline wins: caught `replace_path`'s real
    `Name == get_name(Dir)` precondition by reading `code_server.erl`
    (not the doc prose), and self-corrected an attempted "no blocker"
    deferral of the `/2` cache arities into shipping them (per
    scope-and-completeness).

- **`erly-sys-tokio` and `erly-inet-opts` -- shipped (post-arc
  wave).** `erly-sys-tokio` now completes the sys codec/blocking/
  tokio triple; `erly-inet-opts` (sans-io typed inet-option model,
  layer 3) now backs `net_kernel:setopts/2`. Both former blockers
  closed.

  Note: `erly-sys` partially got it right (ships suspend/resume)
  but still defers six other mutation BIFs. `erly-code` partially
  got it right (ships `purge` / `soft_purge`) but defers code-path
  and load BIFs. Both counted among the affected crates below.

  | Crate | Missing BIFs | Ghost routing target |
  |---|---|---|
  | erly-net-kernel | connect_node, disconnect, start, stop (deferred with real 2-node / self-defeating blockers) | erly-net-kernel-control (does not exist) |

  `setopts` shipped in the post-arc wave (via `erly-inet-opts`);
  only the connect/disconnect/start/stop deferrals remain, each
  with a real blocker (needs a second connected node, or is
  self-defeating over dist). Every other codec's mutation BIFs have
  shipped (see the closed list above) or are legitimately deferred
  with a stated blocker.

  Each missing BIF has the same codec shape as the shipped query
  BIFs: encode args, send RPC, parse typed reply. No engineering
  blocker on any of them. The crates claim `Status: ready` despite
  missing in-domain functionality. The scope docs now flag the
  tension; this entry tracks the implementation work.

  Legitimate out-of-domain items (different I/O model, not
  affected): `global:send/2` (fire-and-forget), `global:trans`
  (fun serialisation blocker), `pg:monitor` (async stream),
  `net_kernel:monitor_nodes` (async stream).

  `persistent_term:put_new/2` is OTP-28.4+ only and has a
  legitimate OTP-version blocker (same shape as the
  `supervisor:which_child/2` deferral).

  Also found during the full per-doc audit sweep (additions):

  | Crate | Missing BIFs / feature |
  |---|---|
  | erly-cluster-fanout | fan_out_to (per-query peer filter; verified: no Ok(skip) path in the closure API -- genuine gap, needs primitive design + dist testing) |

  Shipped in the tail wave: `erly-cprof` pause/0,1,2,3 + scoped
  stop/restart (unscoped stop/0, restart/0 already shipped);
  `erly-cluster-tokio` parity trio (code_which, ets_first_keys,
  nodes_connected). `erly-cluster code:which/1` shipped in the
  post-arc wave (codec + blocking + mock tests + realotp), which
  had created the cluster-tokio `code_which` parity gap now also
  closed. Only `erly-cluster-fanout fan_out_to` remains in this
  table -- trigger-gated on the closure-primitive design.

- **Additional Known gaps from full scope-doc audit.** Found during
  per-doc deep audit of all 155 scope docs. Grouped by crate.

  **Closed in the post-arc wave:** `erly-erl-term` utf16/32 +
  signed + little/native + sub-byte
  segments (only the exotic `little`/`native` sub-byte-multiple
  >8-bit case remains, honestly deferred); `erly-erl-rewrite`
  RenameModule / RenameFunction / ConstantFold (spec-aware,
  variable-renaming, comprehension-desugar remain -- the last
  needs a differential oracle); `erly-io-lib` `~k`;
  `erly-file-host-core` `write_file_info`; `erly-release`
  sys_config/vm_args; `erly-project-probe` SCM URLs (verified: the
  verbose grammar emits URL-only); `erly-trace-tokio` `Limits`;
  `erly-net-kernel` `setopts`. Remaining below.

  **Format parsers:**
  - `erly-erl-term`: utf16/utf32, non-byte-aligned binary sizes,
    signed/little/native segment specifiers (one deferral reason
    was factually wrong; BitBinary already models sub-byte bits).
  - `erly-erl-rewrite`: 6 transforms (type-aware/spec-aware,
    variable renaming, RenameModule, RenameFunction,
    comprehension desugar, ConstantFold) deferred with stale
    reasoning (erly-spec has shipped).
  - `erly-io-lib`: `~k` modifier parsed but Map entries not sorted
    (OTP `k` sets `maps_order => ordered`). Silent divergence for
    unsorted maps.

  **Host crates** (mostly closed in the waves):
  - `erly-file-host-core` `write_file_info` -- **shipped.**
  - `erly-erpc-host-blocking/tokio`: `erpc:cast` + typed
    throw/exit/error shapes **shipped**; only `noconnection`
    mid-call remains -- deferred on an `erly-node-substrate`
    typed-error-seam extension (dropping all exit-delivery errors
    would swallow genuine faults).
  - `erly-supervisor-host-core`: ~~`restart_child/2`, `delete_child/2`~~
    (resolved upstream).
  - `erly-genserver-{blocking,tokio}`: init-continue + tokio
    `trap_exit` **shipped**; only callback-triggered continue
    (`{noreply,State,{continue,_}}`) remains -- needs a core
    reply-enum variant (a separate core known gap).
  - `erly-erldist-tls-tokio` `up_pending`: mis-classification
    fixed (**shipped** -- was wrongly `InvalidConfig`); full
    up_pending coordination deferred consistently across BOTH TLS
    siblings (a paired change, not a one-sided tokio addition).

  **Client crates:**
  - `erly-fprof-blocking/tokio` `start/0`/`stop/0` + `cpu_time` --
    **shipped** (`stop/1` kill/custom-reason deferred).
  - `erly-trace-tokio` `Limits` enforcement -- **shipped.**
  - `erly-net-kernel-{blocking,tokio}` mutations (incl. `setopts`
    via erly-inet-opts) -- **shipped.**

  **Other:**
  - `erly-release` sys_config/vm_args, `erly-project-probe` SCM
    URLs -- **shipped.**
  - `erly-node-blocking`: outbound DFLAG_EXIT_PAYLOAD
    (`DOP_PAYLOAD_EXIT2` for exit/2) and DFLAG_SEND_SENDER
    (`DOP_SEND_SENDER`) -- **shipped** (flag-conditional). The
    synthesised `undef` reply for unimplemented rex MFAs is
    **closed as by-design** (outcome-correct default; see the
    trigger-gated rex-handler-hook note below).
  - `erly-cluster-mutate` (anticipated): `process_flag(error_handler)`
    deferred despite shipping exit/2, code:purge, application:stop.

- **Scope doc audit findings (from scan pass).** The following
  substance issues were found during a read-only scan of scope
  docs. Each needs verification against source before
  implementation. Grouped by crate family.

  **Reconciled in the post-arc wave** (verified against source):
  the cluster family (`code:which/1` shipped; `fan_out_to`
  confirmed a genuine gap -- no `Ok(skip)` path; mutate/read-only
  framing made consistent), node-blocking (deduped double-listed
  global entry; exit-framing prose corrected; direct-exit payload
  framing since shipped; `undef`-sentinel since closed as
  by-design),
  crashdump (reader-vs-writer framing), and childspec (multi-var
  `c_let` implemented). mnesia: `current_state` shipped; the
  FALLBACK.BUP and secondary-index deferrals were verified to
  stand (real grammar/oracle blocker; genuine functional
  duplicates -- the scan's reclassification did not hold). The
  entries below that remain are the not-yet-actioned residue.

  **erly-cluster family (4 docs):**
  - `code:which/1` deferred with consumer language despite being
    called internally (erly-cluster line ~380).
  - Mutation routing to ghost `erly-cluster-mutate` across
    cluster/blocking/tokio. `system_flag` already in scope makes
    the "read-only by design" claim inconsistent.
  - `erly-cluster-fanout`: per-query peer filter (`fan_out_to`)
    rests on false premise. Claimed `Ok(skip)` workaround does
    not exist in the closure API. Verify against source.
  - `erly-cluster-mutate` (anticipated, not yet built):
    `system_flag` routed to ghost `erly-system-mutate`;
    `process_flag(error_handler)` deferral contradicts shipping
    `exit/2`/`code:purge`/`application:stop`; `set_flag` signature
    mismatch between standalone and session forms.

  **erly-node-blocking:**
  - Full `global` participation listed TWICE (Out-of-domain AND
    Deferred) with ghost routing to `erly-node-global-full`.
  - `pg` participation routes to ghost `erly-node-pg`.
  - DFLAG_EXIT_PAYLOAD / DFLAG_SEND_SENDER admit "no engineering
    blocker, low impact" (explicit non-blocker).
  - `undef` reply for unimplemented rex MFAs: **closed as
    by-design** (OTP-sourced analysis in the crate scope doc's
    "Unsupported MFAs"). The synthesised
    `{badrpc,{'EXIT',{undef,[{M,F,A,[]}]}}}` is byte-faithful in
    shape and outcome-correct -- the only good-citizen answer to an
    unmodified OTP `rpc`/`erpc` caller; a bespoke sentinel term
    would break callers matching `{undef,_}`. Residual is
    diagnostic-only, and modern OTP 23+ routes through the
    consumer-owned erpc host anyway. The one remaining thread is an
    optional, trigger-gated rex-handler hook (consistency with the
    erpc/sys/global seams; `undef` stays the default) -- filed in
    the *Now* trigger-gated list in `plan.md`, not an open
    correctness item.
  - Outbound SPAWN_REQUEST referenced as deferred but no matching
    Deferred entry exists (dangling pointer).

  **erly-mnesia:**
  - Secondary index reads (`<tab>_<Pos>.DAT`) are in-domain for
    forensic readers. "Functional duplicates" reasoning is
    authoring cost, not an engineering blocker.
  - `current_state()` helper deferred with "wait for second
    consumer" despite admitting "fold is straightforward."
  - FALLBACK.BUP read misclassified as Deferred (actually
    out-of-domain: different audience, restore tools).

  **erly-crashdump:**
  - Ships `CrashDumpBuilder` (a writer) while claiming "read-only
    crate" in out-of-scope. Doc contradiction; resolve one way or
    the other.

  **erly-childspec:**
  - Multi-var let-binding gap has no engineering blocker, fix is
    small and understood. `Status: ready` in tension.

- **Code issues from scope-doc audit -- all closed (post-arc
  wave).** beam-disasm `ChunkDecode` and relup/appup `SourceParse`
  now carry the typed source; beam-format gained
  `IndexTableMalformed` and dropped the em-dashes; trace-tokio
  enforces `Limits` via the shared `LimitTracker`; boot-script
  `KernelProcess` was a non-issue (enum-variant fields are already
  public). See git log.

- **erly-sys oracle -- partial closure (log/statistics sub-deferral
  remains).** The committed ADR-0008 oracle now covers the query BIFs
  (`get_status/1`, `get_state/1`) and the idempotent-mutation BIFs
  (`suspend/1`, `resume/1`, `no_debug/1`, `terminate/2`, `change_code/4`)
  via `cargo xtask gen-sys-oracle` + escript probe + committed
  `crates/erly-sys/tests/fixtures/sys_oracle.toml` + `tests/oracle.rs`.
  Write+read BIFs remain deferred: `log/2` enable+get and
  `statistics/2` enable+get cycles need multi-step session fixture
  orchestration (mutate the peer's debug/statistics state, then issue
  the read BIF against the same process) that the xtask oracle framework
  does not yet support. The framework today captures one rpc:call reply
  per scenario against a fresh peer process.
  **Trigger:** xtask gains write-BIF fixture setup; or a consumer
  surfaces a wire-shape divergence on the log/statistics reply shapes.

- **`check-reexports` cannot see a re-exported trait's method
  signatures.** The gate analyses one crate's rustdoc JSON at a time,
  and a foreign trait's method items are not in the re-exporting
  crate's index -- so no crate that re-exports a trait is ever checked
  for the types those methods mention, which is exactly the surface an
  *implementor* must spell. A real consumer took a direct dependency on
  `erly-erldist` purely to name `EnqueueError`, which appears in
  `AsyncAdapter::enqueue`'s signature while `erly-erldist-tokio`
  re-exports only the trait. The four dist clients and
  `erly-genserver-blocking` were fixed by hand; eleven profiling and
  pool clients were deliberately left, because they re-export the trait
  as the bound on a generic they instantiate rather than as an
  authoring surface -- widening those would put `DistMessage` /
  `DistEvent` on the public surface of a cprof client that never hands
  one back. Closing it properly means loading every workspace crate's
  JSON up front and following `use` targets into their defining crate.
  A third-party variant exists and is a separate policy call:
  `IfaceProvider::get_ifaces` returns `Vec<if_addrs::Interface>`, which
  the gate will never see because `if_addrs` is not a workspace crate.

  *Measured 2026-08-01, against the committed rustdoc-json corpus.* The
  blind spot is **total, not partial**: a trait defined in the crate
  being analysed is fully checked (its methods are ordinary `function`
  items in the same index), and a foreign re-exported trait is checked
  not at all -- its body is absent from the re-exporting crate's JSON
  entirely, and `reexports.rs`'s `crate_id != 0` skip would drop it even
  if rustdoc inlined it. The same gap covers associated-type bounds and
  defaults, associated consts, the trait's own generic params, and its
  supertraits; associated-type bounds alone are 26 of the lines below.

  **69 crates re-export a foreign workspace trait across 84 use-sites;
  62 carry at least one gap; a naive fix adds 257 ledger lines** -- a
  16-line ledger becomes ~273. `--write-baseline` cannot absorb that:
  new entries are stamped `todo:unreviewed`, which `report()` rejects,
  so all 257 verdicts are hand-written by construction.

  The hard part is policy, not code. The eleven deliberately-left
  clients above are not eleven any more: **~152 of the 257 (59%)** are
  BIF clients in exactly that position, and their exemption reasons
  cannot honestly be copy-pasted -- a crate whose own doctests reach for
  `erly_erldist::Adapter` directly is not the same case as one that does
  not. (An earlier revision named `erly-cluster-fanout` as that example.
  It is not one: its doctest opens `use erly_cluster_fanout::{Adapter,
  FleetSession, Pool};`, so the crate's own re-export is what a caller
  reaches for. The claim rotted when the crate gained the re-export.
  `erly-cprof-blocking` is the crate that actually carries the evidence,
  and it points the other way -- see the closure note below.) The other ~105 are the `NodeSubstrate` family
  and are genuine authoring surface that should be fixed with root
  `pub use`s.

  Two constraints on sequencing. A **transitivity depth policy** is
  needed if a re-exported trait's method returns another workspace
  trait; depth-1 is the defensible default and is what the 257
  measures. And the ledger merge-driver below is a **prerequisite, not
  a sibling** -- landing 257 lines into a file that already conflicts on
  every rebase, while parallel waves are in flight, is the shape that
  cost four painful rebases last time.

  **Closed 2026-08.** The shared corpus loader is in `reexports.rs`:
  every workspace library's rustdoc JSON is parsed once up front, keyed
  by underscored crate name, with a definition-path index so a `use`
  whose target `paths` calls a workspace trait can be followed into the
  defining crate and its items walked through the existing `type_refs`
  machinery. Item ids are per-crate, so the bridge is the definition
  path and the comparison space is the ledger key. Depth 1, written down
  in the code and in `CONTRIBUTING.md`.

  The 257 measured exactly, across 62 crates, and the level-1 result
  reproduced the committed 16-line ledger with no extras and no misses
  before the walk was enabled. The 105/152 split predicted here held:
  the `NodeSubstrate` family was fixed with root `pub use`s across 13
  crates (their scope docs synced in the same commit), and the 152
  `Adapter` / `AsyncAdapter` lines are carried with per-crate reasons.
  The exemption argument is the one the measurement suggested: those
  crates re-export the trait as the bound on `XClient<A>` and never
  author or hand back an adapter, and the caller already holds
  `erly-erldist-blocking` / `erly-erldist-tokio` -- which name the whole
  vocabulary at their own roots -- to construct the connection it passes
  in. `erly-cprof-blocking`'s own lifecycle test is the evidence: it
  authors an adapter and writes `use erly_erldist::{Adapter, DistEvent,
  DistMessage};` rather than reaching for the crate's own re-export.

  The third-party variant (`IfaceProvider::get_ifaces` ->
  `Vec<if_addrs::Interface>`) is untouched and stays out: the corpus
  holds workspace libraries only, so a trait defined outside it is never
  walked, on the same terms as any other third-party type.

  **What depth 1 still leaves, recorded rather than buried.** A
  re-exported trait whose associated item is bounded by another
  workspace trait -- `NodeSubstrate::Mailbox`, `Adapter::Waker:
  AdapterWaker` -- has that bound trait recorded as a name owed, but the
  bound trait's own methods are not walked. So a consumer can name
  `AdapterWaker` and still be unable to spell what `AdapterWaker::wake`
  mentions. No live instance exists: both bound traits are small and
  their vocabulary is already forwarded, which is why depth 1 was the
  right place to stop rather than a corner cut. Depth 2 closes it and
  would want its own measurement first -- the last unmeasured widening
  of this rule turned a 16-line ledger into 168.

- **`todo:pre-dates-the-gate` is checked against `main`'s tip, not the
  merge-base.** Any branch whose base predates a ledger change goes red
  reporting entries it did not touch. Two waves of the burn-down each
  spent effort proving their innocence. The check's actual question --
  "was this gap already carried when the branch started?" -- is
  answered by the merge-base of the working branch and `main`, which is
  also immune to `main` advancing underneath. `ERLY_REEXPORT_BASELINE_REF`
  stays as the override.

- **What a client crate forwards from its sans-io codec is unsettled.**
  `erly-supervisor-blocking` forwards essentially the whole codec
  surface including the `encode_*` / `parse_*` set, citing ADR 0017's
  API-stability commitment; `erly-supervisor-tokio` forwards a smaller
  "tool builders routinely need" set, and includes `ChildStart`, which
  the blocking side does not. The siblings disagree in both directions,
  so at least one is wrong. Decide the policy, apply it to all ~40
  `-blocking` / `-tokio` pairs, and record it under ADR 0017. Survey the
  other families first -- the majority pattern is evidence about what
  the workspace actually decided.

  *Surveyed 2026-08-01; the policy is now decided and the survey says
  the majority pattern is drift, not a decision.* ADR 0017 commits to
  forwarding the sans-io sibling's **typed shapes**. It never mentions
  encoders or decoders, so `erly-supervisor-blocking`'s citation of it
  for the `encode_*` / `parse_*` set -- repeated in its scope doc -- is
  a misattribution. The `encode_*` / `parse_*` question splits 7 crates
  to 4 across the workspace, but only the minority ever wrote down a
  reason (`docs/crates/erly-file-blocking.md`), and **no in-tree code,
  test or doctest calls any of the 393 forwarded function names through
  a client crate.**

  **The rule**: a client makes nameable at its own root the
  reflexive-transitive closure of workspace types reachable through its
  own public API -- every type in its signatures, plus every type
  reachable as a public field or variant payload of one of those -- and
  forwards nothing else from its codec. Codec *functions* are not
  forwarded: a caller driving the codec directly has taken the codec
  dependency deliberately, which is the point of the split. Forward at
  the path the client's own signature prints, so the `erly-cluster`
  two-names-for-one-type test is inherited rather than contradicted.

  Not forwarded, each for its own reason: `RpcEnvelope` (the encoders'
  return type, in no client signature; 21 crates carry it as pure
  surplus, three of them while forwarding zero of the encoders that
  return it); the codec error enum where the client wraps it via `From`
  and never surfaces it; sans-io-only machinery the client does not
  drive; and a type already bound at the root by a pinning `pub type`
  alias, which the nine host-crate ledger entries already settle.

  **`erly-supervisor` is the only BIF-codec family whose siblings
  disagree, and both are wrong.** `erly-supervisor-blocking` does not
  forward `ChildStart`, and `ChildSpec`'s only constructor takes one --
  so a consumer holding only that crate **cannot call
  `start_child_typed` at all**. `erly-supervisor-tokio` does not forward
  `ChildModules`, a public field of the forwarded `ChildInfo`, so a
  consumer cannot destructure one it was handed.
  `erly-rpc-{blocking,tokio}` is a second instance of the same shape.

  Land it in two commits. **Phase 1 is additive**: the 16
  closure-reachable names across 10 crates, which are real consumer
  holes and should not wait behind a policy rollout. **Phase 2 is
  subtractive**: the 393 function names, the 21 surplus `RpcEnvelope`s
  and the one surplus `SupervisorError`. Held apart because it removes
  public API -- permitted pre-1.0, but not something to bury in the same
  commit as a fix for an unusable function.

  Phase 2 is also not enforceable by `check-reexports` as built: the
  `crate_id != 0` skip means the fields and variants of a foreign
  re-exported type are never scanned. The loader that closes the trait
  blind spot above has landed and is the one this needs, but it only
  follows `use` targets that are *traits*; extending it to walk a
  re-exported type's own fields and variants is the remaining piece.
  Phase 1 only adds `pub use` lines and cannot make the gate louder, so
  it was free to go first.

  **Phase 1 is done.** Sixteen names across ten crates, each verified by
  rebuilding the gate's surface walk and confirming it reproduces the
  committed ledger exactly before trusting its transitive extension. Two
  of the sixteen were not style gaps but unusable API: a consumer holding
  only `erly-supervisor-blocking` could not call `start_child_typed`
  (`ChildSpec`'s sole constructor takes a `ChildStart` the crate did not
  forward), and `SystemInfoKey::CpuTopologyVariant` could not be
  constructed by an `erly-system-info` client at all. Both now carry a
  test that names the type through the client root only, because a
  `pub use` with nothing exercising it is how this regresses.

  Two things phase 1 deliberately left, each wanting its own dispatch:

  - **`erly-erldist-{blocking,tokio}`** carry the same shape -- six
    un-nameable closure members apiece (`AltactTarget`, `SpawnOption`,
    `SpawnReplyFlags`, `SpawnResult` under `DistMessage`;
    `AtomCacheError`, `IdentityKind` under `DistError`), and you cannot
    build a `DistMessage::SpawnRequest` without `SpawnOption`. But these
    are transports over the protocol crate rather than a BIF-codec
    triplet, they forward by curated list rather than whole-surface, and
    they are the workspace's most-depended-on client pair. The blast
    radius exceeds the rest of phase 1 combined. `-tls-blocking` matches,
    so there is no sibling disagreement forcing the question.
  - **`erly-trace-{blocking,tokio}`** are the strongest phase-1.5
    candidate: eight names each from `erly-trace-events` reachable
    through the forwarded `TraceEvent` / `TracerError`, so a consumer
    iterating the event stream cannot destructure what it is handed.
    Held only because the family has no `erly-trace` codec crate, so
    whether `erly-trace-events` counts as the sans-io sibling is a
    boundary call rather than a mechanical one.

  The unbounded reading of the rule yields around a thousand rows, and
  the frequency data shows where the workspace has already settled its
  boundaries: `erly-etf`'s `Term` payloads are reached by 56-60 clients
  and forwarded by nought to four, so the boundary is `Term` itself;
  connection-option and error internals from the erldist and epmd
  families sit the same way. Those are boundaries, not gaps.

  For whoever builds the shared loader: rustdoc spells a *struct
  variant's* field list as `kind: {"struct": {...}}`, not
  `{"plain": ...}`. Missing that silently drops every struct-variant
  payload -- it hid `NameLimitKind` on the first pass. `xtask`'s
  `struct_field_ids` already handles both; copy it rather than
  re-deriving.

  Three scope docs already state claims their code contradicts and need
  rewriting under either policy: `erly-supervisor-blocking.md` (both its
  re-export section and a signature it spells
  `spec: &erly_supervisor::ChildSpec` where the code has `&ChildSpec`)
  and `erly-supervisor-tokio.md`, which claims to match the blocking
  sibling and demonstrably does not.

- **Small follow-ups (live items).** Sweep together when a forcing
  function appears.
  - *Closed in the post-arc wave:* `ZeroCreation` unit-test sweep
    (16/16 blocking clients); `EprofMfa`/`CprofMfa` alias removal;
    `with_adapter` framing (only `erly-trace-tokio` still carried
    the stale wording); iter-level guard sweep (verified n/a --
    the `erly-trace-blocking` guard was a one-off; no sibling
    carries the redundant pattern).
  - *xtask `check-scope-docs` block-comment edge case.* The test-count
    heuristic strips `//`-prefixed lines but would still inflate on
    block-commented `#[test]` (inside `/* ... */`). No instances
    currently in the tree; revisit if a test file gains one.
  - *Test charlist-helper divergence -- INVESTIGATED, premise was
    inverted (mostly a false alarm).* The axis-5 flag claimed the
    local `Term::SmallInteger`-based `charlist` helpers would "fail
    against a real OTP peer decoder" vs the canonical
    `Term::Integer` harness helper. A read of the erly-etf codec
    disproved it: OTP emits STRING_EXT for ASCII charlists, which
    erly's decoder maps back to `Term::SmallInteger` -- so the local
    `SmallInteger` helpers are in fact *more* wire-faithful, and
    none of them touch the wire anyway (mock/unit tests). No blanket
    swap performed (it would reduce fidelity). The one genuine
    (dormant) defect -- four helpers using `c as u8`, which
    truncates codepoints > 255 -- was **fixed** to the OTP-faithful
    conditional form (`SmallInteger` <= 255, else `Integer`) in
    `erly-{code,code-blocking,port-info,port-info-blocking}`. The
    remaining `atom_term`/`proper_list` local helpers are wire-
    correct; consolidation to shared harness imports stays a
    cosmetic opportunistic touch, not a bug.
  - *`erly-cover-blocking::native::atom` visibility audit -- MOOT.*
    No `pub fn atom` remains in `erly-cover-blocking/src/native.rs`
    (a prior sweep already resolved it). Entry closed.
  - *`erly-node-blocking` symmetric `_test_inject_mailbox_event`.*
    The tokio sibling has `#[doc(hidden)] Node::_test_inject_mailbox_event`
    (added to drive structured `MailboxEvent::GenCall` etc. in
    tests after the genserver-tokio routing-test gap). The blocking
    Node has no analogue because no current test class needs it.
    Trigger: a `-blocking` test (genserver-blocking routing,
    supervisor-host-blocking event dispatch) wants to inject a
    structured event the wire-decode path produces but `Node::send`
    does not.
  - *ADR 0019 `EprofMfa` / `CprofMfa` alias removal.* Symmetric
    follow-up to the `FprofMfa` removal that landed in the
    2026-06-10 third-pass audit-followup. Same shape: `pub use
    erly_symbols::Mfa as EprofMfa` (resp. `CprofMfa`) in the
    sans-io codec's event.rs lives mid-transition, with
    re-exports through the `-blocking` and `-tokio` siblings.
    `rg "pub use erly_symbols::Mfa as"` enumerates the
    remaining hits. Trigger: opportunistic touch, or roll the
    sweep when one of the eprof/cprof families gets its next
    real fix.
  - *ADR-0024 `with_adapter` framing sibling sweep beyond the
    fprof family.* The cprof/eprof/fprof-tokio scope-doc +
    in-code framing was corrected in the third-pass round
    (removed `#[doc(hidden)]`, leads with production
    multi-family adapter-sharing use case). Other `-tokio`
    capability clients (anchor-tokio, app-runtime-tokio,
    code-tokio, file-tokio, msacc-tokio, persistent-term-tokio,
    process-info-tokio, port-info-tokio, supervisor-tokio,
    sys-tokio, system-info-tokio, trace-tokio, instrument-tokio,
    pg-tokio, net-kernel-tokio, global-tokio) likely still
    carry the template-copied "test-only entry point" framing.
    Mechanical sweep mirroring the fprof family's pattern.
    Trigger: opportunistic touch, or batch when the next
    `-tokio` capability gets a substantive fix.
  - *Redundant iter-level guard sibling sweep across `-blocking`
    session/iterator wrappers.* The `erly-trace-blocking::TraceSession`
    iter-level `if self.stopped { return None; }` was found to
    be defensive duplication of the `next_event` short-circuit
    (third-pass audit). Same shape is plausible across
    `erly-{cprof,eprof,fprof,cover}-blocking` session iterators
    that pair an `Iterator::next` impl with an inner `next_event`
    or equivalent. Mechanical: grep `if self.stopped` /
    `if self.ended` inside `Iterator::next` impls. Trigger:
    opportunistic touch.
  - *`ZeroCreation` per-crate unit-test sweep across the 17
    `-blocking` capability clients.* The shared
    `erly-rpc-blocking::BlockingClient::connect` reorder moved the
    `LocalCaller::try_from` check ahead of the network round-trip,
    so the `ZeroCreation` arm is now reachable from any standalone
    unit test without a real peer. `port-info-blocking` got the
    test as part of the audit-followup; siblings (`pg-blocking`,
    `supervisor-blocking`, `app-runtime-blocking`,
    `code-blocking`, `cprof-blocking`, `eprof-blocking`,
    `file-blocking`, `fprof-blocking`, `global-blocking`,
    `instrument-blocking`, `msacc-blocking`, `net-kernel-blocking`,
    `persistent-term-blocking`, `process-info-blocking`,
    `system-info-blocking`, `sys-blocking`) carry the variant +
    trait impl but no test. Mechanical: lift the port-info test
    pattern. Trigger: opportunistic touch, or a future audit
    flagging the gap on another sibling.

- **`erly-otp-harness` `MockAdapter` modes 5, 7, 8 (design-blocked).**
  Layering rationale recorded in `docs/by-design.md`:
  - *Mode 5: `with_lifecycle_script`* -- `DistConnectionEvent` lives at
    `erly-erldist-blocking`'s tier, not the sans-io `Adapter` tier.
    Implementation requires either a new `MockDistConnection` type or
    broadening the adapter abstraction; design call needed.
  - *Mode 7: `with_handshake_cert`* -- TLS cert-verifier hooks fire
    inside the handshake, before the dist channel exists. Right
    scaffolding is a `MockCertVerifier` impl in
    `erly-erldist-tls-blocking`'s tests or a future
    `erly-otp-harness::mock_tls` module.
  - *Mode 8: `with_panicking_handler`* -- needs a wrapper around event
    dispatch at the consumer-event level, beyond the `Adapter` trait.

- **Multi-toolchain fixture regeneration.** Workspace pins one OTP
  version in `mise.toml`; per-row fixture regeneration is deferred
  consistently across `erly-beam-format` (Open Q5: pre-OTP-28 compressed
  `LitT`), `erly-beam-diff` (compiler-version-bump fixture pair),
  `erly-appup` (multi-OTP fixture coverage), and individual scope docs.
  Infrastructure (`otp-matrix.toml` + `just preflight-matrix`) is wired
  per the standing-background-threads entry; per-crate adoption awaits
  a fixture family that needs row-specific artifacts. **Trigger:** an
  OTP-version-drift finding lands that single-version fixtures cannot
  reproduce.

- **`AtomicUsize::fetch_update` -> `try_update` rename.** `fetch_update`
  was renamed to `try_update` "for consistency"; the old name is
  deprecated. It cannot be switched today: `try_update` is unstable on
  the pinned toolchain (`rust-toolchain.toml` pins 1.94.0; `rustc`
  answers E0658 `atomic_try_update`, rust-lang/rust#135894) and
  stabilises in 1.97. The deprecation is likewise not visible on 1.94 --
  it only warns under the nightly `cargo xtask check-reexports` uses for
  rustdoc JSON, which is why it surfaces at all rather than silently.
  One call site: `crates/erly-epmd-blocking/src/lib.rs` (the
  `RESOLVER_THREADS` cap in the resolver-thread spawn path). Pure
  rename, same signature. **Trigger:** `rust-toolchain.toml` moves to
  >= 1.97 -- do it in the same commit as the pin bump, alongside
  whatever other deprecations the bump surfaces.

## Known bugs (latent)

- **`erly-erl-term` does not implement based floats, which OTP accepts.**
  `erl_scan` scans a fraction after a based integer's `#`
  (`scan_based_fraction` at `lib/stdlib/src/erl_scan.erl:1913-1932`,
  `scan_based_exponent` at `:1945-1959`), so `16#f.f` is `15.9375`,
  `2#1.1` is `1.5`, and `16#1.8#e1` is `24.0`. `lex_number_text`
  (`crates/erly-erl-term/src/tokenize.rs`) returns as soon as the base
  digits run out, so the `.` becomes a term terminator instead:
  `parse_terms(b"16#f.f.")` is `Ok([15, f])` where OTP has one float.
  Accepting input OTP rejects is the failure the oracle's rejection
  corpus guards; this is the other direction, and the oracle's
  `[[input]]` array would catch it the moment a based float is added
  there.

  Found while fixing the number-literal termination rule; deliberately
  left out of that chunk because it is a feature, not a diagnostic fix,
  and it drags in the based-exponent form (`16#1.8#e1`) and its
  interaction with `is_float_literal`, which currently short-circuits
  any `#`-bearing literal to integer. Shape: teach the based branch a
  fraction + `#e`-exponent tail, teach `is_float_literal` (or replace it
  with a flag threaded out of the scan), and add `[[input]]` corpus
  entries for the decimal, hex and binary bases plus the exponent form.
  **Trigger:** the next real change to `erly-erl-term`'s number lexer,
  or a consumer hitting a based float in a `sys.config`.

- **realotp tests: cross-binary EPMD port contention residual.** Within
  a single test binary, `FIXTURE_START_LOCK` serialises and the
  `SHARED_EPMD` OnceLock collapses N spawns to 1. Cross-binary spawn
  contention (M binaries each spawning one EPMD, each retried up to 5x)
  is significantly reduced but not eliminated. Surfaced again during
  the 2026-06 sweep when low-`pids.max` environments hit `EAGAIN` on
  fork/exec mid-preflight (~3600 leaked epmd processes accumulated
  across sessions ate the cgroup pid budget).

  **Mechanism (verified 2026-06 by reading EpmdGuard's Drop):** the
  `Drop` impl for `EpmdGuard` calls `epmd -port X -kill` + `child.kill()`
  + `child.wait()` (graceful + SIGKILL fallback + reap), which is
  correct shape. But `SHARED_EPMD` is `OnceLock<EpmdGuard>` -- a
  `static`. **Rust does not call `Drop` on statics at process exit**;
  the destructor is dead code. The doc comment on `SHARED_EPMD`
  acknowledges "the static is never dropped until the OS reclaims
  the process," but `epmd -daemon` daemonizes (forks + detaches), so
  when the test binary exits, the daemonized epmd is reparented to
  init and survives. No cleanup pass runs unless an external process
  issues `epmd -kill` or `kill <pid>`. This is the leak source.

  **Decided direction (workspace-coordinator):** a small
  `erly-test-epmd` xtask subcommand launched by `xtask preflight`
  owns one EPMD on a port written to `target/erly-test-epmd.port`;
  test binaries read the port file via the `SHARED_EPMD` init path,
  falling back to spawn-own when the file is absent (preserves
  `cargo test` outside preflight). The system-EPMD-on-4369 alternative
  was declined: depending on a daemon outside the test process is
  hostile to CI sandboxing and to environments where 4369 is already
  bound. The Drop-on-static problem is avoided by having `xtask
  preflight` own the EPMD lifecycle explicitly (start on entry, kill
  on exit), rather than relying on Rust-level RAII through a static.
  Chunk shape: new `xtask test-epmd start/stop`, port-file handshake
  in `crates/erly-otp-harness/src/lib.rs`'s `SHARED_EPMD` init,
  explicit `xtask preflight` start/stop bracket.

  **Audit follow-up (low-priority):** the EpmdGuard's Drop impl is
  dead code at present -- a static lifetime defeats it. Either
  delete the Drop (acknowledge the leak by design until the
  coordinator ships) or extract the Guard to a non-static slot used
  by the cluster-path EpmdGuard (which IS short-lived and DOES
  benefit from Drop). The cluster-path's existing `EpmdGuard` use
  is the canonical short-lived shape.
  **Trigger:** the retry budget is exhausted in a preflight run, or
  cross-binary residual surfaces in CI in a way the current
  mitigation cannot absorb.

- **`erly-erldist-tls-tokio::TlsConnectOptions::alive_resolution`
  default flipped to `Decline` (was accept-by-default).** The audit fix
  (F-0002) replaced the hardcoded `resolve_alive -> true` with an
  OTP-faithful `is_pending`-driven decision, exposed via the new
  `AliveResolution` config. Default is `Decline`. Downstream consumers
  that relied on accept-by-default behaviour must set
  `AliveResolution::Replace`. Documented in the scope doc.

- **Blocking `is_process_alive` reports `true` for a killed-but-
  undrained slot.** The blocking node lets a killed mailbox slot linger
  (so the kill reason stays readable as a slot-death error), so
  `is_process_alive` returns `true` for a just-killed non-trapping pid
  until the slot is drained. Mailbox-lifecycle question, not a signal-
  rule one. The conformance battery sidesteps it (asserts the kill
  through the mailbox). Latent and low-stakes (`is_process_alive` is
  racy in OTP too). When addressing the reap timing, re-check
  `erly-node-blocking/tests/unit.rs::exit_kill_to_trapping_bypasses_trap`
  -- its liveness gate is implicitly coupled to the current
  lingering-slot behaviour.

- **Monitoring a remote pid on a never-connected peer strands the
  monitor.** `NodeCore::monitor` (both nodes) sends `MONITOR_P` only when
  the peer is currently connected; when it is not, the monitor is recorded
  and nothing ever fires it. `on_peer_disconnect` only runs for a peer that
  *was* connected, so a monitor taken against a peer that never connects is
  permanently unfireable -- the same shape as the dead-local-pid monitor
  that the immediate-`noproc` fix closed, on the remote half.

  OTP does not have the gap. `bif.c`'s `monitor` BIF, `remote_process:`
  label: `erts_dsig_prepare` returning `ERTS_DSIG_PREP_NOT_ALIVE` or
  `ERTS_DSIG_PREP_NOT_CONNECTED` leads to `erts_monitor_set_dead_dist`
  plus an immediate `erts_proc_sig_send_monitor_down(NULL, id,
  &mdp->u.target, am_noconnection)`.

  Newly load-bearing: `erly-global-host-core` now monitors remote pids
  (OTP's `insert_global_name/6` monitors unconditionally), so a
  registration of a remote pid on an unconnected peer is exactly the
  stranded-entry case the monitor work exists to prevent.

  **Why it was not fixed alongside the `noproc` work.** It is not a
  one-line mirror. OTP auto-connects on `monitor`; erly nodes do not, so
  "not connected" is a state a caller can legitimately be in and then
  leave. And `erly-node-tokio`'s Mode-A outbound capture explicitly does
  not capture `MonitorP` (`capture_outbound`: "spawn replies, monitor /
  exit signals ... are left to drop"), so firing `noconnection` there
  would change Mode-A behaviour for callers running their own transport.
  Deciding whether Mode A should capture `MonitorP`, fire `noconnection`,
  or keep recording, is the real content of this item.

  **Chunk shape:** decide the Mode-A question first; then, in both nodes'
  `monitor`, fire `DOWN noconnection` and record nothing when the target's
  peer has no live sender; sync both node scope docs' `monitor` entries;
  test with a monitor taken before any peer connects.

  Not to be confused with the *stale-creation self-pid* case -- a pid
  carrying this node's own name with an older creation. That one is
  fixed: both nodes' `monitor` now fires an immediate `noproc` for it,
  mirroring `bif.c:802-816`.

## Wave buildout (concurrency waves, remaining)

- **`erly-dist-pool-tokio-local`** (Pattern G: per-core `LocalSet` /
  `LocalAsyncAdapter`). Deferred-with-trigger: a thread-per-core
  consumer surfaces a concrete shape.
- **Wave 8 / Wave 9 scope-reductions** (documented per-crate):
  global-host's cluster-wide lock-set protocol; io-host's extended
  group-leader behaviour; erpc-host's alias-reply / abandon /
  noconnection; code-host's load_module mutation; pg-host's cluster-
  wide CRDT broadcast.
- **Wave 10 deferred-with-trigger:** `tokio-console` integration polish;
  single-threaded async pool variant refinements.

## Per-crate deferrals (survey pointers; detail in each scope doc)

- **`erly-node-tokio`:** alias registry + cluster alias path (OTP-28+
  alias-targeted replies on the node-hosted mailbox). Detail:
  `docs/crates/erly-node-tokio.md` Deferred. **Trigger:** consumer that
  hosts the reply target as a Node mailbox pid (the rpc-tokio client
  path already correlates alias replies independently).
- **`erly-supervisor-host-core`:** `substrate.exit` failure propagation
  from `pump_next` / `escalate_in_flight` -- currently
  `let _ = substrate.exit(...)` (fire-and-forget per OTP `exit/2`
  semantics), which is correct for "target gone" but discards "substrate
  machinery broke." Reachable only for foreign substrates; shipped
  substrates are infallible here. **Trigger:** a foreign substrate
  surfaces.
- **`erly-erpc-host-blocking`:** pool-death observability (if all worker
  threads exit, the host accepts + refuses forever with no signal;
  `JoinHandle`s never observed). Detail:
  `docs/crates/erly-erpc-host-blocking.md` Out of scope.
- **`erly-mnesia`:** differential-oracle coverage for a *populated*
  `snmp` ustruct and `Storage::External` per-node classification --
  both toolchain-blocked (need the `snmp` app configured at table
  creation / a committed backend plugin module), not authoring-effort
  gaps. Detail: `docs/crates/erly-mnesia.md` Deferred.
- **`erly-etf`:** `Term::AtomCacheRef` forces non-dist consumers to
  write match arms for a distribution-only artifact (Open Q1). Pre-1.0
  decision: commit to the shape, or refactor (separate `DistTerm` /
  cache-resolving decoder) before 1.0 stabilises it as a backcompat
  hazard. **Trigger:** 1.0 readiness review.
- **`erly-node-{blocking,tokio}`:** `Node::exit_self` lives on the
  concrete `Node` types, not on the `NodeSubstrate` trait. Models OTP
  `exit/2` BIF self-suicide semantics (rationale in
  `docs/by-design.md` "Why does `Node` have both `exit` and
  `exit_self`?"). **Trigger:** a foreign `NodeSubstrate` impl
  (a custom BEAM VM or otherwise) arrives and needs to express the same
  OTP-faithful semantics; cheap to hoist to the trait then. The
  `erly-node-substrate-conformance` battery should grow a scenario
  asserting exit-self observable behaviour on both backends at the
  same time.
- **`erly-node-{blocking,tokio}`:** per-exit-signal
  `ERTS_SIG_LNK_X_FLAG_CONNECTION_LOST` is not yet modelled. OTP sets
  this flag on exit signals arising from a lost dist connection
  (`erts/emulator/beam/erl_proc_sig_queue.c:1810`); erly currently
  conflates connection-lost exits with regular exit propagation. The
  per-signal flag plumbing in `dispatch_exit_to_local`
  (`force_kill_on_normal: bool`) is the obvious extension point if a
  consumer needs to distinguish. **Trigger:** a consumer surfaces who
  needs to differentiate connection-lost exits from peer-side
  `exit/2`-originated exits (a partition-resilience or audit-trail
  workload).

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Periodic cross-cutting audit (standing).** `docs/process/periodic-audit.md`
  is the maintainer-triggered sweep. Honest deferrals parked with real
  blockers: `erly-erldist-tls-blocking` native-certs (CI-matrix),
  `erly-epmd-blocking` auto-reconnect (creation drift).
- **Phase 9.5 residual.** Two BIFs deferred with unblock triggers
  (`supervisor:which_child/2` -- OTP-28+; `net_kernel:nodes_info/0` --
  opaque internal record); `erly-crashdump-trigger` parked on the peer-
  crashdump-channel design conversation.
- **Multi-OTP fixture follow-through.** `otp-matrix.toml`,
  harness/Elixir version selection, companion-beam matrix, `just
  preflight-matrix` are wired. Remaining: per-crate adoption when a
  fixture family needs row-specific artifacts (see
  `docs/stewardship/multi-otp-fixtures.md`).
- **Serde adoption (ADR 0014).** Shipped on erly-symbols,
  erly-crashdump, erly-etf, erly-trace-events, fprof's siblings.
  Remaining candidates wait for a non-test consumer.
- **Analysis substrate.** `erly-types` + `erly-spec-lower` +
  `erly-types-stdlib` are ready. The tier above (`erly-ir`,
  IR-callgraph, signature inference) is shaped-now / built-at-wiring
  per design doc 04; unscheduled, awaits forcing function.
  `erly-beam-disasm` resolves the external `Type` chunk summary;
  lowering into full `beam_types` semantics is its own work-unit.
