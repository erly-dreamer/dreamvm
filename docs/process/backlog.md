# DREAM backlog

This is the durable queue for unfinished DREAM work. [plan.md](plan.md) names
the current direction, and the [roadmap](../design/roadmap.md) describes the
milestone outcomes. Remove an entry when it is complete; Git history and the
owning design or scope document preserve the result.

The current focused programs have bounded sequencing and completion gates
under [`docs/plans/`](../plans/). Keep this backlog for work outside those
plans, and link rather than copy a focused plan when the same item appears in a
milestone queue.

Use the narrowest owner for new work:

- Put crate-local work in the crate's `docs/crates/<name>.md` deferred section.
- Put cross-cutting bugs and decided features here.
- Put unresolved design questions in `plan.md` until they are decided.
- Put durable architecture decisions in an ADR.

A new difference from the pinned OTP behavior is a bug to fix immediately, not
ordinary backlog work. Run `cargo xtask bif-gap-sweep` after an OTP bump and
keep the standard-OTP-success/DREAM-failure count at zero. Coverage includes
runtime behavior and the per-surface keys listed in
[the OTP bump procedure](otp-bump-procedure.md), not only exported BIF names.

## Current v0.8 priorities

v0.8 finishes Rust and BEAM interoperability, correctness at runtime
boundaries, the performance-parity program, and the test infrastructure needed
to maintain both. Public API contracts, correctness, and performance take
priority over broad packaging matrices. The release bar is the
[Rust interop release scenario](../reference/rust-sdk/acceptance.md#rust-boundary-evidence).

### Deferred-message root enumeration allocations

High-priority performance follow-up: `DeferredMessageBuilder::execution_word_roots_mut`
in `dreamvm-error` requires a boxed iterator. Socket list and framed builders
in `dreamvm-resources/src/socket_delivery.rs` box one root reference, SCTP
boxes four, and `http_delivery.rs` boxes its built/current chain.
`dreamvm-process/src/process.rs::visit_execution_roots_mut` immediately consumes
and drops each iterator while recording `DeferredMessage` roots. Prepared
message slices in `dreamvm-sched/src/root_inventory.rs` admit the complete
inventory again, so every visit pays one allocation/free per live root-bearing
builder. Rootless empty iterators are zero-sized and do not incur this cost.

Replace the protocol with an object-safe lifetime-generic callback:
`fn visit_execution_word_roots_mut<'roots>(&'roots mut self, visit: &mut dyn FnMut(&'roots mut ExecutionWord))`.
Cut all implementations and the process consumer over together, preserving root
order, lifetimes, classifications and census checks. Update the error scope's
protocol description. This is a coordinated runtime-root API change requiring
process, resource and scheduler qualification, rather than a local iterator
edit. Prove exact roots through yielding, collection and resident movement;
exercise real socket list, framed, HTTP and SCTP delivery paths with pinned-OTP
oracles. Confirm temporary allocation removal with populated builders and
multiple queued messages; any nontrivial performance trade needs matched
release A/A and interleaved A/B evidence.

### xtask and test-support consolidation

Verified duplication that survives the shared `workspace_root`, `toml_escape`,
`render_expected_values`, and `rust_files_where` helpers:

- Oracle generators (`crates/xtask/src/oracle/`): the `gen_*` / `verify_*`
  pair and the `build_*` preamble (mise probe, pinned OTP version, committed
  file read) repeat across about fourteen generators, and eight more
  `render_toml` bodies (asn1, bif, crypto, interp, lists, maps, zlib, zstd)
  have shapes that differ only in how captures are keyed. Replace them with one
  driver in `oracle/mod.rs` that takes the per-generator input and projection
  hooks. ADR 0008 requires the gen/verify shape, not the copies.
- Source enumerators: `fixtures.rs`, `surface_inventory.rs`,
  `check_test_deadlines.rs`, `check_doc_style.rs`, `check_runtime_shims.rs`,
  `check_facade_aliases.rs`, `check_process_exit_callers.rs`,
  `version_stamps.rs`, and `bif_gap_sweep.rs` each walk Rust sources with
  slightly different include and exclude rules. Fold them onto
  `workspace::rust_files_where`.
- `SELECTED_PROCESS_BIF_REGISTRY` and `SelectedProcessBifRegistration` in
  `dreamvm-bif-erlang` carry a convergence-era adjective. Rename to
  `PROCESS_BIF_REGISTRY` / `ProcessBifRegistration` in one commit spanning
  `dreamvm-bif-erlang`, `dreamvm`, and xtask.
- `dreamvm-test-harness::compare_etf_map_keys` re-derives OTP's exact-mode key
  order that `erly-etf` already implements privately. Expose
  `compare_terms_exact(a, b)` (a free function beside `compare_terms`, no
  `Ord` impl) from erly-etf in an erly worktree, then delete the harness copy
  and let `canonical_etf_map` sort and dedup with it.

### Completion wrapper and filesystem retry allocation candidates

Two verified low-priority costs remain in `dreamvm-error`; neither candidate
has been measured against the current code. Their changes add branching or
retry state and require a separate measurement slice before adoption.

- `resume::with_reductions` always allocates `ChargedRecipe`, including zero
  charges. `dreamvm-sched/src/code_service.rs` supplies zero for native-info
  replies even though `runtime_native_info.rs::resume_selected_native_info_lens`
  already carries their metadata charge. Return the original recipe for zero;
  keep nonzero charging before refusal or unwind. Check zero, nonzero and
  saturating mixed charges, with native-info and module-load controls.
- `ResumeContext::return_loader_file_error_request` and
  `return_prim_file_list_dir_request` allocate a new retry box on every refusal.
  `LoaderFileRetryRecipe` and `PrimFileListDirRetryRecipe` then call the same
  helper and discard their prior box. File-trap producers have already finished
  the host operation; process-kernel preparation/allocation refusals return the
  intact request. Retain the original retry box after its first allocation,
  using an `Option<Request>` taken for an attempt and restored on retry. Factor
  terminal-latch handling so first-attempt success still needs no retry box.
  Prove repeated-refusal identity, exact request retirement, no replay of host
  effects, and unchanged committed/final-failure latch behavior.

For each candidate, freeze a crate-owned harness and source before measurement.
Count requested allocations and bytes, then run pinned release A/A and at least
seven interleaved A/B repetitions reporting median instructions, cycles and CPU
time. Compare both the targeted path and its ordinary control: zero/nonzero
completions, and initial success/single/repeated file-terminal refusal. Adopt
only a faster or equal and clearer result; retain measured rejection evidence
in the owning performance ledger otherwise. These are untested candidates,
not rejected optimizations or measured throughput claims.

### Term preparation scaling and ownership cleanup

The [term preparation and ownership follow-ups](../plans/term-preparation-and-ownership.md)
own the verified per-message, instruction and BIF preparation costs and unused
ownership protocols. They name concrete source mechanisms, implementation
seams, workload controls and acceptance gates. Prioritize multiplicative
graph work through the existing
[OTP performance gap plan](../plans/otp-performance-gap-closure.md). Proof
telemetry gating and deletion of unused attachment ownership remain separate
coherent chunks. No timing gain is claimed before a matched measurement.

Current-runtime corpus qualification and remaining coverage are owned by the
[conformance plan](../plans/conformance-corpus-breadth.md). The earlier
Elixir external-fun/autoload repair is complete, and its named suites have
completed, classified records. The outstanding recording details below remain
inputs to that plan.

### `dreamvm-term` dead evidence and twin algorithms

Remaining structure work in `dreamvm-term` after the dead-code and
duplicate-helper cleanup:

- **Unread evidence fields.** The resumable progress enums and snapshot
  selections in `persistent_map_store.rs` (`OwnedSemantic*Progress`
  `work_charged`, the map-sort and nested-store-sort `request`,
  `PersistentMapSnapshotSelection` `end`/`has_more`, and the persistent
  mutation, discovery, and projection-rejection payloads) are produced on
  every yield but read by no production caller. Each carries a scoped
  `allow(dead_code)` naming this entry. Delete the fields with their
  constructors, or wire a real consumer.
- **Eager and resumable twins.** `TermBuilder::canonical_map` and
  `SelectedTermBuildMapSort`, and the matching census pair, implement one
  merge-sort-and-dedup and one reachability walk twice (an inline loop over
  `PreparedSemanticOperation`, and an explicit phase machine over
  `OwnedSemanticPairCursor`). Driving the machine to completion inside the
  eager path changes the comparison engine and its work accounting, so
  measure canonical-map term builds (`maps:from_list`-shaped encodes) before
  and after. `run_prepared_hash`/`run_prepared_compare` in the persistent map
  store re-walk the borrowed hash/compare engines the same way and can be
  parameterized over scratch buffers.
- **Equality and ordering header walks.** `resume_exact_header_pair` and
  `resume_ordered_header_pair` share a field schedule but differ in early-out
  and metadata rules; merge only with a differential test over every header
  shape.
- **`persistent_map_store.rs` five-layer decomposition.** `persistent_map_store.rs`
  retains ~20,000 lines of production code across five stacked concern layers:
  (1) representation-neutral semantic kernel and hash/equality engines (lines
  117-2464, 4861-5889); (2) fragment map schedules and module-literal lineage
  (`persistent_map_store/schedules.rs`: lines 2465-4860, 15673-16700); (3)
  resumable owned-map and forest semantic machines
  (`persistent_map_store/forest.rs`: 6882-10732;
  `persistent_map_store/owned_machines.rs`: 5890-6881, 11316-15672); (4) the
  `PersistentMapStore` owner, mutation, and bulk cohorts
  (`persistent_map_store/store.rs`: lines 10733-11315, 16704-18279); and (5)
  snapshot selection, borrowed order, lookup/cursor, and observation
  (`persistent_map_store/snapshot.rs`: lines 18280-20066). Extract each layer
  into `#![forbid(unsafe_code)]` child modules under
  `crates/dreamvm-term/src/execution_word/persistent_map_store/` using
  `use super::*;`, coordinating with the dead-evidence and twin-algorithm
  cleanups above.
- **Build/projection layout twins.** `array_layout`, `extend`, and
  `packed_start_bytes` each have a projection edition that differs only in the
  error constructor; a small `LayoutRejection` trait would remove them but
  touches every call site.
- **Smaller `storage.rs` and fragment-lifecycle twins.** Left after the
  helper extractions: the detached-term and prepared-owned-term install
  arms share an inline commit assembly; the two nested `fail` plus
  `map_fragment_rejection` pairs in the map snapshot and `get_map_elements`
  installs; the non-moving map-update point prologue that repeats its
  `_with_faults` sibling; the flat and HAMT `map_update_*_descriptor_with_open_source`
  pair; the word-validation closure written three times in the map-update
  workspace; the scheduler/lexical refresh and fulfillment twins; the
  `LiveB5Source::open` and `open_region_set_detach` constructors with the
  lazy-open block hand-rolled in three wrappers; the four
  `exact_equal`/`equivalent_equal` forwarders over one flag; the
  `catch_unwind` retirement wrappers in `fragment_lifecycle.rs`; the
  `FragmentGenerationCursor` and manifest `GenerationCursor` mint counters;
  the `refc_info` triple in `binary_storage.rs`; the
  `prepare_point_remove_probe` and `prepare_selected_point_remove` plan maps in
  `otp_hamt.rs`; and the `TrapTuple2Build*`/`RustPanicReasonBuild*` builder
  pair. `ResidentEtsSetStoreVersion` is a forwarding wrapper over
  `ResidentPersistentTermStoreVersion` with one consumer
  (`dreamvm-ets/src/selected_store.rs`); keep only the ETS error mapping.
- **Fault seams on production signatures.** `FragmentHeapCopyFaultPoint`
  arguments, `otp_hamt` `fail_reserve` controls, and the `drop_probe` fields
  are threaded through production types. Move them behind test-only types,
  keeping the twelve `#[cfg(test)]` `_with_fault` wrappers in `storage.rs` as
  the model.

### Share one soft-option store between `SocketState` and the active reader

`SocketInner` in `dreamvm-bif-inet/src/resource.rs` carries seven mirrors of
`SoftOpts` fields (`packet_mode`, `binary_mode`, `header`, `deliver_term`,
`line_delimiter`, `packet_size`, `show_econnreset`) that every soft-option
mutation must publish by hand in `update_soft_opts` (`resource/state.rs`), and
three other setters seed by hand. Proposed shape: hold one `Arc<std::sync::Mutex<SoftOpts>>` in
`SocketInner`, shared with `SocketState`, delete the mirror fields and the
mirror half of `update_soft_opts`, and have `drain_active_frames`
(`resource/reader.rs`) take the lock once per frame pass. Many resource tests
assign `inner.packet_mode` directly and the reader loads
`packet_size`/`line_delimiter` inside its frame loops, so re-measure the
active receive path.

### Remaining small-BIF-crate structure work

- **`dreamvm-bif-crypto`.** The per-file failure-enum folds (projection,
  access, install mappers in `cipher_selected`, `mac`, `generate_key`,
  `mlkem`, `pkey_selected`, `rsa_crypt_selected`) still repeat the same map;
  move the canonical map beside the rejection types in `dreamvm-bif-traits`
  with `From` impls. Cipher resolution (`resolve_cipher`, key and IV length
  tables, `aead_run`) is four name-keyed matches plus a `get_init_args`
  sequence written twice; fold into one per-cipher descriptor table. Four
  worker-result resume recipes share one shape. `Des3CbcState` duplicates the
  legacy CBC loop for `des_ede3_cbc`; delete it only after a known-answer
  test pins the `des_ede3_cbc`/`des3_cbc` output and reset behavior.
- **`dreamvm-bif-zstd`.** The compress/decompress mirror arms in the
  continuation dispatch can collapse over an owner-guarded context trait
  (the guard accessor already did). The 2-symbol link anchor against crypto's
  44-symbol list is a linker question: confirm with a build which shape keeps
  the inventory submissions, then converge the BIF crates.

### Share the inert-transfer cohort ceremony across recipes

`dreamvm-messaging` `Dest` (`DestTransfer` plus `DestCohortForward`,
`DestCohortTransfer`, `DestCohortInverse` in `dest.rs`) repeats the
`SelectedEncodeRecipeCohort*` ceremony in `dreamvm-nif/src/selected.rs`
method for method: `prepare` via `try_reserve_exact(original.capacity())`,
`withdraw` with the empty-and-capacity assert pair, and `prepare_restore` /
`restore` refilling the original allocation. `dreamvm-term` hand-copies the
same ceremony across further type pairs. Proposed shape: one small
`InertTransfer` trait (an associated `Transfer` type with `into_transfer` /
`restore`) and one generic cohort in `dreamvm-nif`, implemented by `Dest` and
`SelectedEncodeRecipe`, so `DestTransfer` collapses into the trait impl. This
is a cross-crate seam change, so land it with the `dreamvm-term` copies as one
coherent chunk and check cohort allocation behavior is unchanged.

### Declare the terminal-cleanup field list once in `dreamvm-sched`

`PreparedResidentTerminalCleanup` (19 fields) and `PendingSelectedResidentTerminal`
(5 variants) each exist twice in `process_kernel/owner_exit.rs`: a resident shape and an
owner-transfer flight twin (`PreparedTerminalCleanupFlight`,
`PendingTerminalFlight`), with 1:1 maps in both directions and an 11-method
`assert_detached_terminal_field_contract` family pinning the field lists.
Only 4 of the 19 fields change type between twins (`nif_init_retirement`,
`ets_clear_retirement`, `trace_callback_retirement`, `active_completion`). Shape:
one `macro_rules!` declaring the field list that generates both structs,
`empty()`, both conversions, and the assert destructures, keeping explicit code
only for the 4 transferred fields. The macro lands in
`process_kernel/owner_exit.rs`; the detached-root
authority (`retain_beam_terminal_detached_roots`) must stay unchanged.

### dreamvm-resources structural follow-ups

Verified leftovers from the `dreamvm-resources` structure audit; each is a
bounded change that was not worth bundling with the dead-code deletions.

- **Re-anchor `tests/loom_current_routing_wake.rs` to `ArrivalIngress`.** The
  model still mirrors the retired `InboxProducer` queue-and-close-bit shape, not
  the accepted/observed frontier, seal, and wake states that
  `dreamvm-process::inbox::ArrivalIngress` owns. `dreamvm-process` already
  builds a loom target (`tests/loom_pid_route_epoch.rs`), so the real type may
  be modelable in place; decide that before extending the mirror.
- **One sequence-trace token.** `OwnedSeqTraceToken` and
  `SelectedEtfSeqTraceToken` share eight scalar fields and a ten-argument
  constructor and destructor. A single token generic over its label removes one
  pair but renames about ninety consumer references across process, sched and
  interp, so land it as its own coordinated change.
- **Single-root bounded socket builders.** The data, framed, list and datagram
  builders in `socket_delivery.rs` repeat the slice bookkeeping, root-count
  boilerplate and complete/yielded disposition that the SCTP builder already
  extracted (`local_roots`, `yielded`, `complete`); their root counts differ,
  so the helpers need a root-count parameter.
- **`BlockingAdmission::owner()`.** `admit_tokio_with_owner` has one caller
  that usually already holds the accounting `Arc`; an accessor on
  `BlockingAdmission` replaces it.

### Concretize the interpreter on `LatencyPolicy`

`SchedulingPolicy` (`dreamvm-bif-traits`) has one implementor, `LatencyPolicy`
in `dreamvm-interp`, yet `P: SchedulingPolicy` is threaded through
`ProcessImpl<P>` and `Dispatcher<.., P>`: about 125 type-parameter sites in
`dreamvm-interp/src/lib.rs` (counted before it was split into modules), roughly 100 more across 15 further files in
`dreamvm-interp`, `dreamvm-sched`, `dreamvm-jit-cranelift`, and `dreamvm-cli`.
Monomorphisation makes the parameter zero-cost, so the case is readability
only. Shape: delete the trait, move the two consts onto `LatencyPolicy` (or
plain constants), and drop the parameter in one mechanical change. Land it
between `lib.rs` and `process_kernel.rs` decompositions or while those files
are quiet, because the churn touches hot dispatch signatures; mark the commit
perf-relevant and confirm with an instructions:u A/B. Reintroduce a
parameterised policy in the change that adds a second pool.

### Collapse `VerifiedAgainst` to one pinned version

`VerifiedAgainst` in `dreamvm-code-server/src/nif_interception.rs` carries an
inclusive `min`/`max` range for the drift check, but every declaration pins
`min == max`: the eight built-in interceptions, the
`register_nif_interception!` doc example, the `dreamvm-rustler-macros`
expansion (both from `CARGO_PKG_VERSION`), and every test fixture. Collapse to a
single `version` field with an exact-match, non-numeric-is-silent drift check,
and update the macro `verified: { ... }` grammar, `dreamvm-rustler-shim`,
`dreamvm-config`, `dreamvm-interp`, `dreamvm-sched` module load, the external
SDK consumer, and the user-facing NIF-interception docs in one change. The
range returns when a package is actually validated across a span.

### Drop the unobservable reply `Vec` from `RustProcess::handle_message_owned`

`RustProcess::handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm>`
promises "independently owned replies", but `DriveRustProcess::drive` discards
the value (`_replies` in `dreamvm-rust-process/src/host.rs`) and `DriveOutcome`
carries none. Every implementor in the workspace returns an empty `Vec`; replies
travel through the scheduler-owned host-effect channel. Change the trait method
to return `()`, delete the reply slot from `drive_selected_with_residents`'s
tuple, and update the ~70 implementors (host-runtime hosts, `dreamvm-test`,
`dreamvm-node*` and `dreamvm-acceptance` test hosts, and the many
`dreamvm-sched` test and in-source fixtures), the crate rustdoc examples, and
`docs/crates/dreamvm-rust-process.md`. Mechanical but touches the public SDK
trait and most crates in one change, so land it as one commit with no other
lane editing `dreamvm-sched` tests at the same time.

### Consolidate `dreamvm-acceptance` test scaffolding

The OS-process and in-process acceptance tests still carry per-file copies of
shared scaffolding. Each item below needs an acceptance run to prove
behaviour-preservation, so none was done blind:

- Daemon spawn: the release-binary locator (`DREAM_CLI_BIN` plus fallback) is
  stated in eight places, `DaemonGuard` exists in `harness/mod.rs`,
  `harness/cluster_lab.rs`, `dist_exit_link_e2e.rs`, and
  `dist_disconnect_node_diff.rs`, and the config writers, readiness polls,
  `epmd_has` probes, and SKIP-and-return starters repeat in
  `interactive_dist_connect_diff.rs`, `slave_start_diff.rs`,
  `inbound_ping_diff.rs`, and `dist_startup_ordering_diff.rs`. One harness API
  should serve all of them; `dist_disconnect_node_diff.rs` is then a scenario
  over the exit-link scaffold instead of a 236-line copy.
- Battery-diff template (driver compile, OTP oracle, two-daemon lab,
  parse-and-diff): `decode_charlist` is byte-identical in seven files. Move
  driver staging, dual compile, and the diff loop into
  `tests/harness/battery_diff.rs`.
- Four private in-process mutual-TLS mesh harnesses (`tls_mesh.rs`,
  `partition_heal.rs`, `multi_peer_remote_monitor.rs`, `dynamic_member.rs`)
  become one parameterized mesh-node harness module.
- `ClusterLab` client helpers (drive-with-retry, await_ping, mesh-wait, boot_lab
  wrappers) are re-declared in about nine test files; make them methods.
- The single-daemon boot/runtime/cert preamble (about 20 lines, 18 sites in
  `liveview_deep_wire.rs`, `channels.rs`, `http2.rs`, `phoenix_features.rs`,
  `live_dashboard_os_data.rs`, `perf.rs`, `serving_saturation_pinned.rs`,
  `liveview_wire.rs`) becomes one `boot_single_daemon` helper.
- The LiveView scrape/join/await-reply protocol is implemented in
  `ws_load.rs`, `cluster.rs`, `liveview_wire.rs`, and `liveview_deep_wire.rs`;
  keep one driver in the library on top of `dreamvm_acceptance::ws`.
- `ws_load.rs` result reporting: seven near-identical result structs with
  hand-written `to_json`, a renaming `run_mix_class`, and inline percentile
  closures beside `percentile_fn`. One report schema and one renderer.
- `ws_load::build_client_config` rebuilds the rustls config per call while the
  harness caches it in `https_client_config`; share one cached builder.

### Rename the "Rustler" vocabulary on the NIF call document

`NifLoadTermDocument`, `NifCallTermDocument`, and their `NifLoad*` companions in
`dreamvm-bif-traits/src/nif_load_term.rs` are named and documented after Rustler
module-load callbacks, but their producers and consumers span `dreamvm-nif`,
the scheduler's tracer-event documents, BIF-side ETF encoding, and the
interpreter. Rename to the domain name (selected NIF call semantic document)
across those crates in one mechanical change.

### Drop the "Selected" prefix from the `dreamvm-nif` public API

`dreamvm-nif/src/selected.rs` names its ordinary public API after the authority
selection that produced it (`SelectedEncodeRecipe`, `SelectedEncodeSource`,
`SelectedDecodeProgress`, the `Selected*DecodeState` family, the
`SelectedSemanticTermDocument*` session types, and the `SelectedTermDocument`
and `SelectedNode*` re-exports), and the file is named the same way. Rename to
the plain domain names, re-export the `dreamvm-bif-traits` document types under
their own names, and split the file by content (encode, decode, semantic
document). The names cross into `dreamvm-host-runtime`, `dreamvm-messaging`,
`dreamvm-fiber`, `dreamvm-native`, and the derive crate's generated code, so land
it as one workspace-wide mechanical change together with the NIF call-document
vocabulary rename above.

### Re-record the two corpus throughput benchmarks on an idle host

socket_ttest_SUITE and socket_traffic_SUITE still lack recorded DREAM failure
reasons. Re-record them on an idle host and confirm stable reference verdicts
before interpreting timetrap-dependent failures. Existing case verdicts alone
cannot detect a changed failure reason.

### Three corpus suites stopped finishing

efile_SUITE, socket_SUITE, and shell_SUITE still have incomplete records with
unclassified aborts. Reduce the actual failure, distinguish host contention from
runtime behavior, and complete or classify each record. A partial record must
not contribute agreement claims.

<a id="1-the-interop-buildout"></a>

### Unsettled signal ordering differs from OTP for self-directed effects

`crates/dreamvm-cli/tests/dream_effect_script_diff.rs` settles every step, so
it compares delivered effects. Without that pause it finds two divergences
that predate it, both about a signal a process sends to itself and the
process's own immediate state:

- `monitor/3` on a dead pid: OTP queues the `noproc` DOWN behind later
  self-sends and keeps the monitor listed until the signal queue is fetched;
  DREAM delivers the DOWN in program order and drops the monitor at once.
- An alias send to one's own alias followed by `unalias/1` with no receive
  between: OTP drops the message (the unalias wins over the signal in
  transit); DREAM delivers it.

Settle the ordering rule against OTP's signal-queue fetch points, then lift
the pause for the shapes that match.

### The interop buildout

ADR 0029 owns the architecture. Task guides live in
[`docs/reference/rust-sdk/`](../reference/rust-sdk/README.md), and detailed known limitations live in
[`known-issues.md`](../process/rust-interop-known-issues.md).

- **Joint runtime delivery.** Same-pid calls, one mailbox, application Rust and
  the intended Rustler profile, and performance recovery are covered
  in the [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md)
  and [process contract](../design/process/rust-beam-process-convergence.md). Keep their
  current contracts and completion criteria there rather than duplicating
  the implementation queue here.

- **Network compatibility.** Close the standard-OTP successes recorded in the
  `dreamvm-bif-inet` scope: classic socket metadata, `prim_inet:open`, modern
  `socket` registry and global-control behavior, open options, and options that
  currently report success without taking effect. Keep the differential gap
  list current.
- **Bulk-BIF continuations.** Audit operations whose pinned OTP implementation
  traps and move those with an unacceptably large single-turn bound onto the
  process-owned CPU continuation seam. Jiffy encode/decode already use that
  seam; their remaining indivisible operations and bounds are documented in
  the jiffy crate scope.
- **Runtime-boundary audit.** Keep process-home lifecycle, node monitoring,
  timers, calls, replies, and eval behind scheduler-owned effects. Audit new
  native APIs for scheduler state leaking into host tasks. In-process shutdown
  deadlines remain cooperative; hard preemption requires a process boundary.

- **Resource budgets.** Design Rust-owned memory and scheduling limits only
  after process homes have real attribution and preemption semantics. BEAM heap
  size and reductions do not account for Tokio tasks or OS threads, and an
  in-process VM is not a hostile-tenant sandbox. Additive limits belong at the
  Rust spawn boundary, not under invented OTP `process_flag` names.
- **Distribution policy.** Multi-worker named distribution is migration-stable
  and covered by real two-worker connection, relationship, lifecycle,
  migration, and shutdown tests. The policy layer should own seeds, reconnect
  backoff, membership
  changes, rolling replacement, and application-aware migration; do not bake
  one deployment topology into the VM-local runtime. Fixed local clusters
  remain the narrow in-process composition.
- **Mixed-language assembly blockers.** Keep the checked Rust, Mix, rebar3,
  and Gleam development and embedding paths working. Defer broad production
  packaging until the VM, SDK, and performance work is settled. Later work
  includes Rust toolchain acquisition, offline Hex/package-cache policy,
  producer overrides, pinned OTP/Elixir source acquisition, and a deliberate
  runtime-content manifest. Drive virtual-resource additions from real
  application behavior.
- **Self-hosted parallel Elixir compilation.** The retained ported-NIF
  application's ordinary default Mix producer can terminate with the boot
  driver's drained-queue sibling-wait diagnostic. Pinned OTP completes
  `Kernel.ParallelCompiler.compile(["lib/ported_nif/native.ex",
  "lib/ported_nif.ex"], return_diagnostics: true)` from
  `examples/ported-nif`; the current DREAM control produces no result within
  its bounded diagnostic run. Compiling `native.ex` alone completes on both,
  and a small failed-on-load module with a consumer also completes on both.
  Finite all-home queue and original-worker reduction snapshots show active
  compilation during the diagnostic window. They do not establish the cause
  of the later producer failure or prove deadlock. Resolve the original
  compiler completion and boot-driver liveness boundary without raising its
  budget or treating static sibling capability as progress. The Rustler
  assembly uses the existing explicit host compiler tool while its executable
  and complete profile probes run on current DREAM.
- **Embedded SDK compiler deadline failure.** The external
  `embedded-child-tools` consumer's
  `mix_can_reenter_the_embedding_binary_without_host_tools` control fails at
  the first VM's `compile:forms/2` stage under the original shared ten-second
  `compile_and_load_blocking` deadline. The integrated gate and two unchanged
  prebuilt-test retries reproduce it. A prior integrated run passes the same
  control, so the failure remains unresolved rather than diagnosed as runtime
  liveness, compiler cost, or host contention. Attribute the original compiler
  completion and cancellation boundary without widening the deadline; preserve
  the empty host PATH, two independent VMs, and child-command assertions.
- **Application-scale compilation.** Keep `Node::compile_and_load` small and
  ergonomic for generated Erlang modules. A real application compiler should
  consume bundle or development-overlay files, preserve source identity,
  resolve includes through the VM resource view, and load a coherent module
  set. Elixir and Gleam front ends should meet the same abstraction; do not
  grow epp, include, and dependency-graph concerns one option at a time on the
  helper.
- **Child-command policy.** Replace temporary PATH links with a per-VM resolver
  at the port-spawn boundary. Preserve ordinary OS child behavior by default;
  let embedders allow, deny, redirect, package, delegate, or clearly reject
  named commands. DREAM language entry points should resolve to the supplied
  runtime. Platforms without processes need explicit in-process providers.
- **Remaining testing capabilities.** Cluster wrappers, connection fault
  injection, and virtual time have landed their foundations. The
  [testing design](../design/testing/testing-experience.md) owns the remaining
  determinism/replay, failure forensics, invariant monitors, per-VM overlays,
  snapshot-fixture research, cross-boundary hooks, property/differential tools,
  and performance assertions. Build the next capability for a real testing
  consumer, reuse current TestCluster and clock seams, and add the BEAM veneer
  with that capability. Do not restart the completed first increments.

- **Test-helper ergonomics.** Add helpers only when an external checked
  workflow demonstrates the need; these candidates fold into the testing
  experience program's forensics pillar when it starts. Candidates are:

  - a `#[dreamvm_test::differential]` attribute;
  - codec property strategies;
  - readable state snapshots and delivery assertions;
  - trace-sequence assertions after native-pid tracing stabilizes;
  - truncation-aware differential errors that retain stderr and bounded
    wait-until-dead sampling;
  - incident bundles after stitched trace enrichment is available.

  Consider a file fixture helper only if real large fixtures make `Vm::load_erl`
  and `load_ex` awkward. Prefer committed fixtures or in-VM compilation when
  exact `erlc` output is not under test.

### Performance parity

ADR 0023 keeps the ring, gen_server, sieve, Mix compile, binary parsing,
counters, ETF, socket-list, and timer residual rows active through v0.8. The
measured state of record is [`docs/perf/status.md`](../perf/status.md).
Re-measure and profile before selecting an optimization; old ratios and
proposed levers are not a current verdict. Use compiled fixtures for
micro-probes; raw `-eval` expressions mostly measure `erl_eval` overhead. Use
instructions, CPU, elapsed time, contention, and memory according to the
question. Flat instructions do not exclude a cache-coherence or synchronization
win. The [performance plan](../plans/otp-performance-gap-closure.md) governs
current retention and checks. The historical observations below identify
questions to remeasure, not current-tip shares or fixed gain thresholds.

- **Generation-scoped native invalidation.** The old VM-global sync_epoch
  clearing implementation has been removed. Retain its
  [measured lesson](../perf/runs/jit-admission-and-invalidation-2026-08-19.md)
  when extending the current native binding service: unrelated module loads
  must not discard reusable text or admission history unnecessarily, while
  exact generation, dependency, purge, and continuation leases remain valid.
  Measure the current product; rebuilding the removed cache is not a task.

- **Compiler-proven bit-syntax resume.** Compare current non-Resume match-context
  construction with a compiler-proven Resume path on the real parser workload.
  Preserve BsStartMode and cursor/GC semantics instead of guessing the mode
  from a runtime register. The
  [historical bisect](../perf/runs/binparse-regression-bisect-2026-08-19.md)
  supplies a hypothesis, not current instruction counts or a promised gain.

- **Real dependency-tree compiler throughput.** Measure current independent
  Mix build roots with Phoenix and its Erlang dependencies. Attribute cowlib,
  ranch, rebar3, and compiler execution separately. The earlier 53x observation
  predates C1/C3 and is not current standing. The
  [performance plan](../plans/otp-performance-gap-closure.md) owns recovery;
  the [conformance plan](../plans/conformance-corpus-breadth.md) owns the
  compile/run identity and crossed artifact checks.

#### Structural programs

- **Native call coverage.** General tail calls, cross-module recursion,
  non-member call-outs, and deoptimization with preserved inputs remain useful
  coverage work. Implement them through the current
  [statepoint contract](../design/native/native-statepoint-kernel.md) and
  [delivery plan](../plans/runtime-architecture-ceiling-removal.md), ordered by
  actual native opportunity. The archived
  [Gate-2 program](../design/archive/gate2-jit-program.md) and
  [BeamAsm study](../design/jit/beamasm-architecture-study.md) preserve research,
  not an instruction to restore the removed executor or old dispatch authority.
- **Full-corpus object-emission fallbacks.** The representative pinned-OTP
  native-text corpus leaves `beam_ssa_bool`, `cerl`, `dialyzer_utils`,
  `pubkey_cert`, `ssh_options`, and `erl_lint` at the stable
  `leaf-y-depth-join` rejection, while `leex` and `snmp_misc` reach a Cranelift
  verifier rejection. Preserve typed interpreter fallback and the raw-BEAM
  identities recorded in the
  [production-envelope evidence](../perf/runs/native-text-production-envelope-2026-08-09.md).
  Resolve each family through the ordinary compiler admission and verification
  contract. Do not make the corpus tool reinterpret a missing object as a
  physical artifact actual or weaken fail-closed object emission.
- **Message-operation owner cost.** C3's joined boxed resident and RunLease are
  current; old by-value checkout measurements do not reject that current
  implementation. Attribute lookup, lease, alias, wake, fold, and snapshot work
  across a complete message transaction. Prefer scope reuse and fewer wrappers
  under the [operation-cost design](../design/runtime-operation-costs.md),
  preserving mailbox order and exact monitor identity. Same-pid apply and
  external-home receive share the [process contract](../design/process/rust-beam-process-convergence.md).
- **Construction and native-boundary copying.** Use the current explicit
  heap and canonical Fragment owners. Attribute direct, cold-slot, record-byte,
  and shape misses before changing growth or backing. The
  [operation-cost design](../design/runtime-operation-costs.md) and
  [delivery plan](../plans/runtime-architecture-ceiling-removal.md) own the work;
  the former owning-term arena is not the current architecture. Public owned
  and lexical Rust values retain their existing boundary rules.
- **Remaining identity terminal evidence.** Qualify connection-scoped retained
  state, disconnect/restart terminals, and multi-VM behavior through current
  VM identity domains and canonical Fragment/word owners. Cover identity keys
  in maps, ETS, registries, and Mnesia before changing collection policy.
  ADR 0040's wrapper foundation already exists; its removed owning-Term
  representation is not a second implementation to restore.

#### Measured lanes

- Reopen the bounded CRIU/Firecracker checkpoint experiment only under the
  [checkpoint and restore research contract](../design/future/checkpoint-restore.md).
  It requires a checkpoint-aware application, lifecycle-hook ownership, stable
  artifact provenance, and an agreed host environment. Do not build a
  test-only or VM-native snapshot mechanism from an OS-image spike.
- Attribute current reduction-accounting work with matched diagnostic controls.
  A counting-off experiment cannot qualify scheduler semantics or become a
  shipped policy merely because it is faster. Widen the per-VM policy API only
  for a real embedder; preserve default BEAM accounting and preemption.

- Extend [`subsystem-measurements.md`](../perf/subsystem-measurements.md) with
  distribution round trips, process-exit fanout, active tracing, cold
  file/code paths, and QLC before optimizing those areas. Recheck
  [`investigate-later.md`](../perf/investigate-later.md) against current code
  and a measured row.
- Inline JIT bit-syntax field decoding; add `bs_get_tail` and
  `bs_get_binary2` admission; cover never-returning call-outs and the remaining
  `is_tuple`/`test_arity` Y-source cases. Use the current admission design and
  corpus evidence rather than old task numbers.
- Re-profile socket-list delivery through current B5 construction, collection,
  and trap resumption. The
  [July regression](../perf/runs/subsystem-rebaseline-2026-07-17.md) profiled the
  retired arena/collector; it supplies a workload to recover, not the current
  evacuation cause. Remove duplicate charlist construction only with the
  ownership proof for the actual resumed result.

- Elide the redundant second charlist build when socket-list trap results resume,
  but only with a proof that the cross-process copy can be skipped safely.
- Reduce large jiffy-decode term-construction and ownership cost. The ordered
  EJSON row does not cover final `return_maps` construction; keep tiny-call
  dispatch overhead separate from parser work. See
  [`jiffy-split-2026-07-15.md`](../perf/runs/jiffy-split-2026-07-15.md).
- Reduce native-boundary payload copying: borrow contiguous iodata and adopt
  owned binary buffers where ownership permits. Sequence this with the term
  model rather than creating competing representations.
- Reduce the `$gen_call` monitor/reference lifecycle overhead, using OTP's
  `gen.erl` path as the reference. The process-row design owns the structural
  end state.
- Revisit `pending_wakeups` wake hints only after a fresh profile shows value;
  classify plain user sends separately from timers, signals, and monitors.
- Establish report-first throughput and conversion floors for the Rust crypto,
  jiffy, and zstd NIF replacements. Compare crypto to OTP's C NIFs, jiffy to
  OTP jiffy, and zstd to its C reference; assert zero allocations for borrowed
  conversion paths, and retain a boot-scan check. Promote gross regressions to
  gates.
- Reopen type-chunk consumers only with fresh evidence. Existing guard-elision
  work produced identical CLIF because erlc and the lattice already supplied
  the facts. See [`type-chunk-plumbing.md`](../perf/ideal/type-chunk-plumbing.md).
- Move performance attribution sampling into the live node and add an
  acceptance-tier N>1 WebSocket test that asserts zero errors at `+S32`. See
  [`meter-fix.md`](../perf/experiments/meter-fix.md).
- Revisit non-serving-port migration only when a workload triggers it. The
  serving-socket case is already covered.
- Attribute current resident-owner synchronization and deep-prefix selective
  receive with real traffic. Compare cheap short FIFO receives with long scans
  and message removal. Add a signal index only if current profiling identifies
  repeated message-dominated scans; preserve shared message/signal fold order.

- Narrow conservative X-register roots only when an exact independent
  liveness source exists. A prior resume-instruction approximation omitted
  roots and caused a use-after-free. The contract is in the
  [`dreamvm-gc` scope](../crates/dreamvm-gc.md).
- Benchmark `binary:part`, `split_binary`, and repeated parsing over the landed
  checked shared-window substrate. Measure both avoided copies and the
  retained-parent memory tradeoff while keeping OTP's through-512-bit copy
  threshold and `binary:copy/1` escape exact.
- Qualify the current inbox hot path with real arrival, receive, cancellation,
  and signal workloads. Reuse the
  [one-mailbox contract](../design/process/process-home-mailbox.md) and existing
  ordering fixtures. The removed inbox_recv benchmark is not an entry point.

- Re-measure newly spawned process latency on a quiet host before changing the
  current fixed-owner bounded park and arrival-notice or owner-local `Action`
  design. A future consuming owner-granted transfer needs its own handoff
  measurement.
- Treat system_information:load_report/0, compat-tool startup, and short-lived
  Gleam discovery as current compiler/interpreter and cold-start workloads.
  Attribute scanner/parser work before inventing separate subsystem fixes.

- Move file I/O off scheduler threads if profiling shows scheduler blocking.
  Long-running host-task I/O already uses the Tokio blocking pool.
- Replace the dual `file_server_2` path only if a measurement shows a
  meaningful cost. Retire the OTP boot child and whole-file intercept together;
  see `ka3-ka4-native-file-front-door.md`.
- Finish trace-tool compatibility:
  - maintain smoke tests for `observer_cli` and `etop`;
  - qualify the optional custom meta callback ABI against pinned OTP before
    extending the current mandatory `enabled/3` and `trace/5` contract;
  - implement concrete port trace targets and event behavior for the accepted
    `ports`, `running_procs`, `running_ports`, and `scheduler_id` flags;
  - extend `trace_delivered/1` only when another complete producer and consumer
    is selected. The current selected barrier covers owner-local process-tracer
    call and send events across every physical scheduler. Module and IP tracer
    drains, sequence tracing, profiling, and the default composition remain
    outside that cutoff and must not inherit its completion claim;
  - join process trace state under one ordered authority before optimizing
    trace-session teardown. `SessionMap` contributions, collapsed PCB flags
    and tracer identity, match-spec `silent` and enable or disable actions,
    module-tracer removal, inheritance, and cross-scheduler publication must
    not overwrite one another. Carry stable contribution order through
    explicit, `new`, spawn, and link inheritance rather than map traversal;
    publish revisioned effective state without unordered raw PCB writers; and
    retire only the destroyed contribution. Prove both update and destroy
    orders, reversed sibling delivery, distinct-tracer fallback, match-spec
    and module-removal interleavings, exit and respawn, and a pinned OTP
    lifecycle differential. Keep the remaining non-call per-session fan-out
    gap explicit. The broader match-spec and multi-session edge semantics are
    described in
    [`beam-observability-surface.md`](../design/observability/beam-observability-surface.md).
  `lcnt` remains out because DREAM has no OTP-shaped locks to count.
- Measure the implemented `compile_pattern/1` Aho-Corasick path against the
  current bar.
- Run `scripts/perf-dist-throughput.sh` against live C BEAM with
  `PAYLOAD_LARGE >= 65536` to validate the large leg across fragmentation.
- On a quiet, memory-bounded host, run the Phoenix ping-pong, fanout, presence,
  HAMT, and X-register-scale measurements described in
  [`remaining-perf-rigs.md`](../design/testing/remaining-perf-rigs.md). Use
  `systemd-run MemoryMax` and bounded counts. Add a `--payload-size` option to
  `ws-load-client` for large-payload fanout; add cross-node and browser-render
  coverage separately.
- Re-test the N>1 trailing `io:format` loss under migration. Determine whether
  directory-authoritative monitor routing fixed it or whether IO replies have a
  distinct strand bug. See
  [`serving-multisched-stall.md`](../perf/experiments/serving-multisched-stall.md).

### Erly consumption

Fix erly-owned behavior at that owner and validate its affected DREAM consumer.
Coordinate cross-repository changes without duplicating identity or wire logic.

- Consume erly crates as their DREAM consumers become real:
  `erly-trace-events`, `erly-tracer-client`, `erly-dist-pool-tokio`,
  `erly-process-info-tokio`, `erly-system-info-tokio`,
  `erly-persistent-term-tokio`, `erly-global-tokio`, `erly-anchor-tokio`,
  `erly-net-kernel-tokio`. Crash-dump output and the optional code-host service
  already consume their erly owners; do not track adding those dependencies as
  new work. Their current contracts live in the logging and host-runtime scopes.
- Treat `erly-etf` as the leading 1.0 candidate and clean DREAM's thin
  wrappers first. Finish the `erly-sys` ADR 0008 oracle. Consume
  `erly-code-blocking` and `erly-port-info-blocking` codecs when erly ships
  them rather than duplicating them.
- Do not use `erly-*-blocking` in DREAM's Tokio runtime. Keep BEAM
  `gen_server` and supervisor behavior in OTP bytecode; the erly cores are only
  for native Rust processes on `DreamSubstrateTx`. Static-analysis crates need
  a JIT consumer. Full `erly-cluster*` control-plane and offline mnesia/DETS/
  disk-log/ETS readers remain outside DREAM's participant role.
- Route OTP features to their erly owner: RPC to `erly-rpc-tokio`; distribution
  RTT to `erly-rpc-tokio`/`erly-erldist-tokio`; profiler formats to their
  profiler crates; crash dumps to `erly-crashdump`; cluster operations to
  `erly-cluster*`; cross-node info, `sys`, `net_kernel`, `global`, and
  `persistent_term` to their matching crates; NodeSubstrate convergence to the
  substrate/service-host crates; pid atomicity to `erly-symbols`.
- Route `net_kernel:dflag_unicode_io/1` to `erly-net-kernel-tokio` if a
  distribution consumer needs it.
- Keep the small-message distribution throughput lever in erly's async RTT
  path. DREAM-side encoding and copying did not move the row. Judge the
  `perf-dist-small-msg-zerocopy` branch on its own efficiency, not as the RTT
  fix. See [`docs/perf/status.md`](../perf/status.md).

### Correctness and parity work

- **Native code coverage substrate (`code:coverage_support/0` and `code:set_coverage_mode/1` etc.).**
  OTP 27+ introduced the native code coverage API in the `code` module (`code:coverage_support/0`,
  `code:set_coverage_mode/1`, `code:get_coverage_mode/0,1`, `code:get_coverage/2`, `code:reset_coverage/1`).
  DREAM currently returns `false` from `code:coverage_support/0`, its `code:set_coverage_mode/1` and
  `code:get_coverage_mode/0,1` providers in `dreamvm-bif-erlang` (`src/stdlib.rs`) validate the mode and
  return `none` without persisting coverage state, and `code:get_coverage/2` and `code:reset_coverage/1`
  always raise `badarg`.
  Implementation plan:
  1. Add coverage state/mode tracking (`none`, `function`, `function_counters`, `line`, `line_counters`)
     to the VM runtime configuration/registry.
  2. Update `code:coverage_support/0` BIF to return `true` (or gate on an engine feature).
  3. Wire persistent mode state in `code:set_coverage_mode/1` and `code:get_coverage_mode/0,1` in `dreamvm-bif-erlang`.
  4. Introduce per-module coverage counters/bitmaps in loaded module representation across `dreamvm-ir`,
     `dreamvm-code-server`, and `dreamvm-interp` (dispatching coverage increments on function entry or line instructions).
  5. Implement `code:get_coverage/2` and `code:reset_coverage/1` in `dreamvm-bif-erlang` to read/clear coverage counters.

- **Selective receive marker optimization (`recv_marker_reserve/bind/use/clear`).**
  The BEAM compiler generates selective receive optimization instructions (`recv_marker_reserve`,
  `recv_marker_bind`, `recv_marker_use`, `recv_marker_clear`) when creating references for calls such
  as `gen_server:call/2,3`. These allow the runtime to record the current tail of the message queue
  and skip scanning older messages when awaiting the reply matching that reference. In `dreamvm-interp`
  (`src/lib.rs`), these instruction handlers (`op_recv_marker_reserve`, `op_recv_marker_bind`,
  `op_recv_marker_clear`, `op_recv_marker_use`) are currently no-ops. While receive semantics remain correct,
  processes with deep mailboxes suffer an O(N) traversal penalty.
  Implementation plan (Option B):
  1. Add a 4-slot marker cursor array to `dreamvm-process::Inbox` (`crates/dreamvm-process/src/inbox.rs`).
  2. Implement `recv_marker_reserve` to allocate or mark a marker slot.
  3. Implement `recv_marker_bind` to bind the reference term to the marker slot with the current mailbox tail.
  4. Implement `recv_marker_use` to start the receive scan from the bound marker position rather than the head.
  5. Implement `recv_marker_clear` to release the marker slot when the receive completes.

- **`erlang:system_info/1` complex introspection keys (Step 2).**
  Step 1 wired pure static, VM-configuration, and SPARC keys (`compat_rel`, `schedulers_total`,
  `schedulers_active`, `constant_pool_support`, `beam_jump_table`, `literal_test`, `break_ignored`,
  `eager_check_io`, `halt_flush_timeout`, `modified_timing_level`, `hipe_architecture`,
  `ets_realloc_moves`, `message_queue_data`, `delayed_node_table_gc`, `tolerant_timeofday`,
  `multi_scheduling_blockers`, `normal_multi_scheduling_blockers`, `taints`, and SPARC keys).
  The remaining complex introspection keys still raise `RustPanic`:
  `allocator`, `dist`, `heap_sizes`, `instruction_counts`, `loaded`, `procs`, `sequential_tracer`
  (direct BIF path), `all_schedulers_state`, `check_io`, `compile_info`, `cpu_quota`,
  `decentralized_counter_groups_map`, `dist_ctrl`, `embedded_3pps`, `emu_args`, `ethread_info`,
  `ethread_used_tse`, `io_thread`, `max_integer`, `port_tasks`, `reader_groups_map`,
  `schedulers_state`, `scheduling_statistics`, `snifs`, `thread_progress`,
  `total_scheduling_statistics`, `update_cpu_info`, and tuple forms `{internal_cpu_topology, _}` /
  `{memory_checker, _}`.
  Implementation plan:
  Incrementally implement query types in `dreamvm-process::process_bif::SelectedSystemInfoQuery`,
  lower them through `runtime_system_info.rs` / `system.rs`, and route in `dreamvm-bif-erlang` matching
  OTP `erts/emulator/beam/erl_bif_info.c`.

- **Migrate built-in OTP NIF resource emulations to `MagicPayload`-backed references.**
  On pinned OTP 29.0.5, every NIF resource term created via `enif_make_resource`
  resolves through `erts_mk_magic_ref` to an internal magic reference: it prints
  as `#Ref<0.x.y.z>` (`erts_internal:term_to_string/2`, `io_lib:format("~p", [R])`),
  `ref_to_list/1` formats it as `"#Ref<0.x.y.z>"`, `term_to_binary/1` encodes it
  successfully as `NEWER_REFERENCE_EXT` (tag 90, creation 0), and `binary_to_term/1`
  round-trips to the same term while the resource remains alive in the same VM.
  While DREAM's Rustler NIF layer (`crates/dreamvm-resources/src/native_resource.rs`)
  and compiled BIF handles (`re:compile/1`, `ets:match_spec_compile/1`, `binary:compile_pattern/1`)
  already mint `MagicPayload`-backed references (`builder.magic_reference(reference, payload)`),
  DREAM's built-in OTP NIF emulations (`prim_buffer`, `prim_file`, `prim_socket`, `prim_tty`,
  `zlib`, and `crypto` cipher/streaming state) still construct legacy `ResourceRef`
  (`LexicalTermClass::Resource`, documented in `crates/dreamvm-term/src/resource.rs:105-112`
  as a "legacy DREAM-only representation"). While `is_reference/1` and `erts_internal:term_type/1`
  treat `LexicalTermClass::Resource` as a reference, it diverges on:
  1. `erts_internal:term_to_string/2` / `io_lib:format`: prints `#Resource<...>` instead of `#Ref<0.x.y.z>`.
  2. `erlang:term_to_binary/1`: raises `badarg` instead of encoding `NEWER_REFERENCE_EXT` with weak same-VM recovery.
  3. `erlang:ref_to_list/1`: raises `badarg` even though `is_reference(R)` returns `true`.
  Implementation plan:
  1. For each built-in resource producer (`prim_buffer`, `prim_file`, `prim_socket`,
     `prim_tty`, `zlib`, `crypto`), mint a magic reference via `vm_registries::current_or_fallback().mint_magic_ref()`
     (with weak same-VM recovery via `MagicPayload::with_save_hook` or a shared built-in resource
     recovery registry analogous to `NativeResourceDomain::save_magic_reference`) and construct
     the term using `builder.magic_reference(reference, payload)`.
  2. Update consumer BIFs in those modules to extract handles via `value.with_magic_ref(...)`
     (accepting either `with_magic_ref` or `with_resource` during migration).
  3. Retire `LexicalTermClass::Resource` and `ResourceRef` once all built-ins are migrated.

- **jiffy `copy_strings` and sub-binary decoding.** jiffy returns decoded
  strings as sub-binaries of the input unless `copy_strings` is set, so a small
  string keeps the whole input alive. DREAM always builds an owned copy and
  accepts `copy_strings` as a no-op. A sub-binary result would need the
  continuation to build windows over the retained input binary, but the decoder
  flattens an iolist into a private buffer first, so only a plain binary input
  could share storage. Decide whether the saved copy is worth a second string
  path before changing it.

- **`os:set_signal(Sig, default)` after the signal was armed.** OTP restores
  `SIG_DFL` through `sigaction`. DREAM stops forwarding and disarms its watcher,
  but Tokio keeps the libc handler it installed for the life of the process
  (`tokio/src/signal/unix.rs`), so a signal that was ever `handle`d or `ignore`d
  stays swallowed instead of regaining its default action (for example SIGTERM
  or SIGQUIT terminating the VM). A signal never armed already has its OS
  default. Closing it needs a safe `sigaction` binding or ownership of signal
  registration outside Tokio; confirm against `erts_set_signal` in
  `erts/emulator/sys/unix/sys.c` with a probe that `kill`s the VM after
  `handle` then `default`.

- **`dreamvm-cli` flag-source and AOT-leg consolidation.**
  (a) The effective flag source (`vm.args` plus inline `erl_flags`) is re-read
  and re-parsed at eleven `daemon_cmd/` sites (`read_vm_args` then
  `erl_flags_to_vm_args`). They are not interchangeable: eight propagate a read
  failure (`resolve_config` epmd args, `effective_otp_logger_level`,
  `projected_vm_args`, `collect_daemon_env_tuples`, `configure_code_path`,
  `has_erl_remsh_arg`, `configure_init_args`, `collect_shim_entries`) while three
  swallow it with `if let Ok` (`collect_vm_args_flags`,
  `daemon_sys_config_sources`, `apply_cgroup_advisory_defaults`), and
  `projected_vm_args` also validates `-mode` per source. Compute one
  `EffectiveFlags { vm_args, inline }` in `run_inner`/`run_node`, thread it where
  `args` and `effective_vm_args` travel today, and drop `inline_runtime_vm_flags`,
  but first decide whether the three tolerant sites keep ignoring an unreadable
  file (the strict sites normally fail first, so the tolerance may be dead) and
  pin that with a test; otherwise the unification changes error behaviour.
  (b) Two `-args_file` readers (`expand_erlexec_args_file`, token level with a
  128-file depth cap, erlexec quoting, and `-extra` / `--` partitioning, and
  `read_vm_args_recursive`, parsed `VmArgs` with no depth cap) carry independent
  cycle and splice rules. They answer different questions (the launcher argv
  rewrite versus the flag model), so a shared reader has to own tokenizing, cycle
  and depth policy and let each caller convert; the two tokenizers differ today,
  so pin the shared behaviour with a differential against `erlexec.c` first.
  (c) `build_cmd.rs` still carries the static-artifact provenance and link-plan
  encoders (`encode_static_artifact_provenance`, `linked_static_artifacts`,
  `encode_static_artifact_link_plan`, `read_static_beam_entry`, their types and
  magic constants) behind a call that always passes an empty application list.
  Shrink `materialize_static_application_artifacts` to the empty catalog
  production consumes and delete the rest with its unit tests, after confirming
  what the generated `build.rs` and link probe read from `provenance.bin` and
  `link-plan.txt`.

- **`dreamvm-native-code` ABI quick-check and file splits.**
  `AbiHeader::check`, `AbiCompatibilityError` and `AbiVersion::supports` have
  no production caller; either route `manifest.rs` `validate_abi` and the jit
  prefix check through `check` or delete them and the lib.rs quick-start.
  Split `diagnostics.rs` into `identity` and `codec`, and `manifest.rs` into
  model, codec, and per-product graph validators; consolidate the three
  hand-rolled LE codecs' fixed-width primitives and bounded-length guard
  (`artifact.rs`, `manifest.rs`, `diagnostics.rs`) first, since it touches the
  same lines.

- **ssl client OCSP stapling (`{stapling, ...}` connect option).** OTP's `ssl`
  client negotiates a certificate status request and validates the staple with
  `public_key:pkix_ocsp_validate/5` (`lib/ssl/src/tls_handshake_1_3.erl`,
  `lib/public_key/src/public_key.erl`). `dreamvm-bif-crypto::ocsp`
  (`validate_staple`, `cert_is_issuer_of`) is a differential-tested mirror of
  the validator with no production caller, and `public_key:pkix_ocsp_validate/5`
  has no BIF surface. Expose the validator to BEAM code as
  `public_key:pkix_ocsp_validate/5` so OTP's `ssl.beam` can call it. The node-wide `[tls] stapling` `dream.toml` knob was removed: OTP has
  no such switch.

- **Bounded diagnostic rendering.** Large failing ETF values can amplify into
  enormous stderr and expensive Common Test failure processing. Qualify current
  diagnostic output separately from decode/collection, and bound rendering
  without truncating the actual Erlang exception value or changing behavior.
  The historical dump and retired collector profile do not establish today's
  owner or cost.

- **Remaining SCTP helper boundaries.** Close supported address-list and
  connectx_init behavior with the required OS/library interfaces and live-peer
  controls. Classic peeloff already uses the Linux getsockopt path. Preserve
  the actual current host-capability limits rather than claiming that every
  libsctp operation is still absent.

- **Distributed application partition heal.** Qualify DREAM's nodeup
  hand-back against OTP, which deliberately leaves both halves running after
  a partition heals. First make the harness sever and restore a link without
  the seed dialer immediately redialing. Cross-node lock serialization already
  has coverage; it does not decide partition recovery.

- **Launcher flag semantics.** Qualify remaining +B break modes, +K, and +M
  behavior against the declared launcher contract. Use live PTY controls for
  SIGINT/break handling. Distinguish documented backend-specific limits from
  accepted flags whose promised observable effects are absent.

- **Native Windows clock replay.** Run the paired VmClock correction and
  single-mode finalization laws on native Windows, preserving virtual-clock
  behavior. The current real-BEAM time-offset monitor differential already
  covers two tagged monitors on one observer; its existence is not unfinished
  infrastructure. Requalify affected clock behavior when its contract changes.

- **Node-wide enumeration and trace selection.** Complete or qualify
  system_info(procs) using current owners. Session process-domain all/existing
  selection uses the original global exclusion and physical-seat grants;
  legacy all and Port-domain bulk enable still need a complete consumer.
  Verify actual target records, returned counts, and publication ordering.
  Remove the old four-surface measurements from current claims; a correct
  global count does not establish global record inspection.

- **A failed `-eval` in the example harness reports no reason.**
  `check_source_free_erl_eval` prints only `Error! Failed to eval:` followed by
  the expression it ran, matching OTP's `erl`. When the
  `ported NIF differential` stage failed, that left nothing to act on: the
  actual cause (`{badmatch,0}` from `erlang:trace/3`) only appeared after the
  same expression was re-run by hand wrapped in a `try`. The harness runs the
  binary itself, so it can wrap the expression and surface class, reason, and
  stacktrace on failure instead of making the next reader rediscover them.
  Worth pairing with the environment note that cost the most time on that hunt:
  the stage runs with `env_clear` and only `PATH`, `HOME`, and an empty
  `ERL_LIBS`, from a temp directory, so an inherited-environment reproduction
  can pass while the stage fails.

  Related, in the example itself: `PortedNif.rustler_logger_dependency_probe/0`
  asserts a bare `1 = :erlang.trace(...)`. It would be a stronger differential
  if it compared against the pinned OTP the way the rest of the corpus does,
  rather than hard-coding the count.
- **Gleam ecosystem suites still need anchored coverage.** The locked Gleam
  build-project fixture runs stdlib list transformations and Unicode/string
  FFI on DREAM and pinned OTP. A real `gleam_otp` counter actor also covers
  one-for-one restart, subject calls, selective monitor receives and supervisor
  shutdown. These bounded consumers do not replace anchored package suites or
  establish complete API coverage. Extend corpus acquisition through the
  existing package locks and runner. See
  `docs/plans/conformance-corpus-breadth.md`.
- **Ejected example builds cache a vendored erly that nothing invalidates.**
  `dreamvm build --eject` extracts `dreamvm-cli`'s embedded source zip into
  `<eject>/.dreamvm/source/{dreamvm,erly}`, and the assembled workspace
  compiles against that copy rather than the sibling checkouts. Both lower
  layers are sound -- `embed_source` emits a per-file `cargo:rerun-if-changed`
  for every packed erly file, and the extraction step prunes and rewrites the
  tree byte-exactly on each run -- but nothing regenerates
  `examples/*/build/assembled/` outside an explicit
  `cargo xtask check-<example>` run, and no recipe cleans it. Between runs the
  tree is a frozen snapshot with no relationship to erly, which has already
  misled source searches. Decide whether the eject step should be cleaned by a
  recipe, stamped against its inputs, or left uncached; separately,
  `add_source_tree` emits no directory-level `rerun-if-changed`, so an erly
  file that is *added* rather than modified does not repack the zip.
- **Two Rust-to-BEAM call-path diagnostics point away from the actual rule.**
  Both surfaced while writing the calling-beam example; both are wrong-signpost
  errors rather than missing features.
  `MfaParseError::Format` renders as "mfa string must have the form
  `module:function/arity`", which is misleading for the most common Elixir
  target: `"Elixir.Foo:bar/1"` *has* that form and still fails, because an
  uppercase-initial module is not a bare Erlang atom and needs quoting
  (`"'Elixir.Foo':bar/1"`). The message should name the quoting rule when the
  module segment fails to parse and the input starts with an uppercase letter.
  Separately, a non-`#[import]` item inside a `#[beam_module]` module fails as
  `expected `fn`` at the offending token; the macro knows the rule ("every item
  needs `#[import]` or `#[import(inline)]`") and should say it. `MfaParseError`
  lives in erly, so that half coordinates with the erly consumption lane.
- **Crypto `notsup` audit.** Check every intentional absence against the
  pinned OTP build. X448 is now in the safe-Rust default build (the `x448`
  crate). The optional OpenSSL backend covers SRP, RSA X9.31, DSS, Ed448, and
  brainpool/binary curves. SRP remains out of the default build until a mature
  runtime-sized constant-time Rust modular-exponentiation backend exists. Ed448
  stays on the OpenSSL backend until a stable (non-pre-release) safe RFC8032
  Ed448 signing crate exists (`ed448-goldilocks` 0.14.x is still pre-release).
  Keep SLH-DSA under its separate dependency trigger and the optional-backend
  boundary established by ADRs 0026 and 0027.
- **Argon2 direct-MFA version edge.** The reference C NIF accepts any `u32`
  version and includes it in the Argon2 initial hash. RustCrypto 0.5 models
  only versions 16 and 19. DREAM is exact for those versions (the package
  wrapper normalizes to 19) and temporarily returns `-26` for other version
  integers. Revisit when the backend can represent a raw reference version;
  do not fork or locally reimplement Argon2 solely for this uncommon direct
  NIF-stub call.
- **Classic `high_watermark`/`low_watermark` busy-port flow control.** Both
  watermarks are stored, reported, and inherited exactly as OTP reports them,
  but nothing consumes them: DREAM has no send-queue depth to compare against,
  so a port never goes busy and a sender is never suspended. Closing this needs
  a modelled send queue on the connected socket, not an option fix. `delay_send`
  is only a batching hint and stays outside the parity verdict. The remaining
  modern-host operation tail is enumerated in the inet crate scope and the
  parity register.
- **`busy_dist_port` system_monitor arm vs `async_dist` (minor nuance).** The
  `async_dist` flag now correctly skips dist-busy SUSPENSION. OTP's `busy_dist_port`
  system_monitor event is suspension-linked on the main path (so it too skips for
  async_dist), but OTP ALSO fires it un-`ignore_busy`-gated on the fragmented-send
  -continue path (`dist.c:3746`). DREAM gates only the suspension, not the monitor
  arm. Niche system_monitor detail, not suspension/differential-relevant -- close
  only if a real consumer observes it.
- **Portable spawn options.** Implement non-Unix `arg0`, stdio, and child-handle
  behavior with target-local differentials. Unix already matches the pinned
  OTP and Elixir behavior.
- **Debugger introspection.** Extend the supported register/frame inspection
  contexts to remaining tail, post-body, intercepted, trapped, internal and
  native stops through their original execution owners. A missing context
  currently refuses only the query and preserves the suspended target.
  Per-module load-time instrumentation flags remain separate work in
  [parity closure](../plans/otp-parity-closure.md#debugger-and-frame-introspection).

- **Message-delivery observability counters have no producers.** Under
  `test-observability`, the local-delivery, mailbox-enqueue, payload/off-heap
  copy, alias-stage, and I/O-reply-intercept counters in
  `dreamvm-process/src/message_observation.rs` are never written outside
  `cfg(test)`: the `ProcessState::record_resident_*`, `record_transfer_delivery`,
  `record_fast_*`, and `record_io_reply_intercept` wrappers in `table.rs` have no
  callers, and the alias `Transfer` stage and `record_alias_revalidation` are
  `cfg(test)`. The CLI observation report and the scope doc's conservation laws
  still read them as live. Either wire the producers from the delivery paths or
  delete the counters, the wrappers, the CLI report lines, and the laws together.

- **Collapse the per-event resident publication copies in `dreamvm-process`.**
  One protocol is written once per trace/signal event kind and should become a
  generic over the per-event parts:
  - `inbox/publication.rs`: eight `PrevalidatedResident*Publication::install_for_scheduler_terminal`
    bodies and six `prepare_resident_*_publication` methods repeat the
    guarded term build, the Inventory / RootScratchAllocation / TermDomain
    retry-or-fatal mapping, and the postcommit construction. Replace them with
    one `PrevalidatedResidentMessagePublication<Parts>` plus one install; the
    twelve private `Retry`/`Fatal` preparation-failure enums become one
    `PreparationFailure<T>`. The twin `PreparedResidentSignalCommit` and
    `PreparedResidentEntryCommit` structs differ only in which counters they
    bump.
  - `inbox/trace_recipes.rs`: `ResidentCallTraceRecipeKind` and `ResidentCallTraceShape` carry
    the same variants (Shape swaps each `Option<OwnedTerm>` for a presence
    flag); `into_prepared_parts` / `from_prepared_parts` copy between them
    (about 300 lines). Store the shape plus `roots: Option<Vec<OwnedTerm>>` on
    the recipe instead.
  - `table.rs`: `PreparedResidentDeliveryRoute` has 41 `prepare_*` methods, about
    24 of which are `Signal::X { .. }` -> `PreparedResidentSignalBatch::try_identity`
    -> `PreparedResidentSignalDelivery { route, batch }`. Two constructors per
    error shape (`prepare_identity`, `prepare_identity_recover`) replace them;
    `dreamvm-sched` is the heavy consumer, so change the call sites with it.
  - `tests/selected_owner_exit_replacement_source_guard.rs` greps `table.rs`
    for `FixedRecipe(` / `OwnerReasonRecipe(` / `replace_deferred_reason(`
    text and will veto the consolidation above. Replace
    `deferred_replacement_excludes_fixed_and_consumed_roles` with a behavioural
    test through the `prepare_selected_owner_exit` harness: call
    `replace_deferred_reason` and assert fixed-recipe and noproc reasons stay
    unchanged while owner-reason recipes adopt the replacement. Likewise replace
    the remaining behavioral substring assertions across all four
    `tests/selected_*_source_guard.rs` files (`selected_monitor_down_mailbox_source_guard.rs`,
    `selected_owner_exit_replacement_source_guard.rs`,
    `selected_resident_message_publication_source_guard.rs`, and
    `selected_system_monitor_publication_source_guard.rs`) with behavioral tests
    over the real APIs, keeping only the true privacy/constructor-capability
    guards.
  Land these together in one lane, since they touch the same publication code.

- **`gen_tcp:recv/2,3` length wraps as an int32 in OTP.** `prim_inet.erl` (line
  821) and `inet_drv.c` (lines 12289 and 13129) carry `Length` as a C `int`, so
  a `Length` of 2^31 or more behaves like a negative or zero length and
  `2^32 + K` behaves like `K`. DREAM answers `{error, enomem}` for anything over
  the 64 MiB `TCP_MAX_PACKET_SIZE` bound. Probe the pinned OTP for lengths
  around 2^31 and 2^32, then decide whether the wrap is worth reproducing or
  belongs in `upstream-footguns.md`.
- **Accept and connect dup the descriptor after dequeueing the connection.**
  `SocketState::new` duplicates the descriptor for option calls. At the
  descriptor limit that dup fails with `EMFILE` after `accept(2)` has taken the
  connection off the listen queue, so the peer sees a close and the caller gets
  `{error, emfile}`; OTP fails `accept` before dequeueing, leaving the
  connection queued for a retry. Removing the dup (borrow the descriptor from
  the retained write half or a `socket2::SockRef`) removes the failure point.

### Acceptance and test infrastructure

- **Durable worktree build isolation.** The local tracked Cargo-config override
  can be lost on checkout, rebase, or stash. Existing guard/init scripts detect
  and repair it; direct Cargo still depends on that repair. Decide whether a
  stable environment or untracked config can preserve target and scratch paths
  through Git operations without weakening per-worktree isolation.

- **Measure and simplify the current validation tiers.** Capture stage costs
  from the current integrated sweep before claiming a speedup; the historical
  2,153-second run is not today's baseline. Reuse the next required acceptance
  run rather than adding a full sweep to a local spike. Give feature resolutions
  separate on-disk targets only if measured locking or rebuild churn pays for
  the extra cache and orchestration. Consolidate CLI/workspace test support only
  when a real shared consumer needs it; both already use the toolchain resolver.
- **Reduce repeated stock-Rustler oracle build cost when it dominates.** Compare
  a source-backed recorded oracle or reusable artifact with the current
  differential. Key any reuse to source, dependency, toolchain, target, feature,
  and fixture identity; changed inputs must invalidate it. A cached result
  cannot replace qualification of a changed callback boundary.
- **Many-VM test harness, conditional on measured spawn cost.** Start with the
  existing TestCluster/LocalCluster boundary. Prove order independence and
  cleanup despite process-global canonical packed atom indices and VM-local
  admission. Preserve crash containment and identity/resource isolation.
  Smaller test-process overhead alone does not justify a new shared framework.
  The [conformance harness](../design/testing/conformance-harness.md) owns the
  current engine, acquisition, and recording contracts.

- **Large source-escript compiler throughput.** The process-edge behavior
  differential reaches no authored row before its existing execution cap when
  DREAM compiles its large `main/1`. Original dispatch attribution reaches
  `compile:forms/2`, Core folding, and SSA normalization and evaluation.
  A bounded caller capture qualifies `maps:from_list` / `maps:from_keys`
  total-order sorting through the retained semantic-pair service. Its binary
  insertion sort can require quadratic row shifts, but the observed key
  cardinality and order do not establish that as the dominant cost or a replay
  defect. Keep the process behavior probe on pinned committed bytecode and
  retain the separate erlc/escript compiler differentials. Resolve this
  compiler execution cost without changing their deadlines or oracle.

`just preflight` uses cargo-nextest for workspace tests. The remaining
developer-velocity problem is the serial `just acceptance` suite. Parallelize
it by isolating EPMD ports, node names, TCP ports, temporary directories, and
OTP-oracle processes. Then audit ignored oracle tests for safe parallelism. A
flake means the isolation is incomplete.

The historical compiler attribution in
`docs/perf/runs/erlang-compile-forms-attribution-2026-08-19.md` compares the
retired arena and snapshot collectors. It does not describe current test
features or justify budgets for the sole B5 collector. Current measurements
must identify the actual build profile and workload.

- **Attribute unresolved HTTP and escript startup failures in the mixed
  workspace sweep.** The integrated borrowed-process-scope and keyed-host-store
  sweep reports `HTTPD_EMPTY_RECV` in
  `httpd_serves_files_matching_c_beam` (HEAD) and
  `httpd_mod_chain_matches_c_beam` (range and authentication responses).
  `framed_tcp_packet_size_matches_otp` separately exits before its packet probe
  with `system_limit` at `epp:epp_request/1` during escript source parsing.
  The same frozen workspace test binaries pass their exact focused filters
  with the sweep's scratch directory and Rust stack setting. Separate
  package-focused HTTP controls also pass. These controls do not establish
  host load as the cause or resolve the original failures. The finite active
  credit debit still precedes HTTP frame publication, and the rearm wait arms
  notifications before checking durable state; no missing credit publication
  is demonstrated. OTP `epp.erl` monitors the preprocessor at the reported
  line; its reply wait can also propagate that process exit. The startup
  failure does not establish a packet-size divergence. Retain both the failed
  sweep and the focused executable identities, output, and environment under
  the on-disk `http-scope-keyed-triage` scratch directory. Reproduce and
  attribute these boundaries before changing runtime behavior, deadlines, or
  oracle results.

  The process-placement milestone sweep also reports zero of nine result rows
  in `controlling_process_edge_semantics_pin_otp` after EPP startup raises
  `system_limit`. The exact same compiled test passes with matched
  `RUST_MIN_STACK`. Its failure-time cause remains unknown; the later resource
  snapshot does not explain it. On recurrence, distinguish monitor-setup
  refusal from the EPP worker's propagated DOWN reason through existing
  diagnostics before changing runtime behavior, deadlines, or the oracle.

- **Attribute unresolved lifecycle and distribution sweep observations.**
  The terminal full preflight sweep reports the following failures. None
  has a focused retry on the joined runtime fixes yet. These observations do
  not establish a regression, host-load cause, or performance-only limitation;
  reproduce the original tests before changing semantics, deadlines, or oracles.

  `dream_mnesia_concurrency_diff::dream_mnesia_contended_txn_multi_scheduler_matches_otp`
  reports four completed workers and counter value four, versus forty on OTP.
  The [Mnesia transaction owner](../design/otp-surface/mnesia.md) retains its
  historical qualification; the loopback-heal item is a different scenario.

  `global_converge::global_locker_round_trip_completes_under_tight_rpc_budget`
  times out in `global:sync/0`. The [acceptance owner](../crates/dreamvm-acceptance.md)
  covers real node readiness and distribution RPC, not a synthetic locker.

  `dream_process_edge_parity_diff::unlink_hides_the_callers_half_before_target_acknowledgement`
  exits unsuccessfully on DREAM without the expected result rows. Attribute
  the actual exit before inferring a caller-half visibility difference; the
  [scheduler relationship owner](../crates/dreamvm-sched.md) and
  [link BIF owner](../crates/dreamvm-bif-erlang.md) retain that contract.

  `gss_composed_stress_probe::gss_composed_gen_server_sys_proc_lib_stress`
  reaches its existing slot limit without a terminal result. Attribute its
  actual retained callback, mailbox, or reply boundary under the
  [scheduler owner](../crates/dreamvm-sched.md); no particular leg or cause is
  established by that terminal observation.

- **Attribute the unresolved Task shutdown reason difference.** A workspace
  sweep reports `task.shutdown_exit` as `{:exit, :noproc}` on DREAM versus
  `{:exit, :bye}` on pinned OTP in
  `dream_elixir_concurrency_diff::elixir_concurrency_battery_matches_otp`.
  The unchanged frozen test binary passes its exact filter in 63.36 seconds;
  a separate paired execution of the original shutdown subcase also agrees
  on `{:exit, :bye}`. Reproduce the owning test with `cargo test -p
  dreamvm-cli --test dream_elixir_concurrency_diff
  elixir_concurrency_battery_matches_otp -- --exact --nocapture`.
  These focused checks do not rerun the full workspace sweep or establish a
  cause or fix. Receive markers are inert, and no overtaking of an already
  committed original monitor DOWN is demonstrated. Attribute the failure
  before changing terminal ordering, deadlines, or the oracle.

- **Attribute the intermittent custom-monitor-tag timeout.** A workspace
  nextest run observed `my_tag timeout 'DOWN'` instead of `my_tag {c,1} 'DOWN'` in
  `dream_erl_eval_noshell::dream_monitor_custom_tag_drives_down_first_element`. The same
  compiled test passes its exact filter in 1.28 seconds. Reproduce with
  `cargo test -p dreamvm-cli --test dream_erl_eval_noshell
  dream_monitor_custom_tag_drives_down_first_element -- --exact --nocapture`.
  Both immediate-death and live-target paths retain the observer's tag before
  monitor publication; the source audit does not establish a cause. Locate
  the missing DOWN before changing registration, receive deadlines or tags.

- **Attribute the intermittent TLS close-probe timeout.** A workspace nextest
  run reached the 90-second bound for the `recv_after_close` shape in
  `ssl_socket_close_recv_diff::closing_a_tls_socket_ends_its_receives_like_otp`.
  The same compiled test passes all its shapes in 79.92 seconds on rerun.
  Reproduce with `cargo test -p dreamvm-cli --test ssl_socket_close_recv_diff
  closing_a_tls_socket_ends_its_receives_like_otp -- --exact --nocapture`.
  The shape prints only its final verdict, so absent output does not identify
  a stalled receive: application startup, connection, handshake and close also
  precede it. Identify the stalled phase before changing wake custody or
  deadlines; neither the rerun nor the source audit establishes a fix.

- **Distribution bulk-send deadline ordering.**
  `dream_streams_large_messages_to_an_otp_sink_without_a_wait_per_message` in
  `dream_dist_round_trip_latency_diff.rs` declares
  `scaled(Duration::from_secs(120))`, or 1200 seconds in the workspace test
  profile, against the default 180-second nextest cap.
  `check-test-deadlines` fails on this ordering. This records a static budget
  mismatch; measurement and corrected sizing belong to the owning CLI
  performance work, preserving its original workload and oracle.

- **Acceptance test deadline ordering.**
  `session_cookie_round_trip_returns_200`
  does not run: it needs `acceptance/phoenix_app/_build/prod/lib`, which only
  `just acceptance-fixtures` produces, so under the workspace nextest sweep it
  prints its skip and returns in 0.4s. (`just acceptance-fixtures` currently
  fails at its `mix hex.audit` step on advisories in the pinned deps, which is a
  separate problem but is why no measurement of the real path is recorded here.)
  And its 245s is 240s of HTTPS `GET /` deadlines over localhost plus a 5s
  connect wait -- the two cheapest legs it has -- while the leg that can actually
  wedge, booting the acceptance Phoenix app on DREAM's interpreter through
  `BootExecutor::run`, has no deadline at all. Sizing the two request legs down
  would clear the check and leave the real hazard exactly as unbounded as it is
  now, so the fix wants a bound on the boot leg and a measurement of the whole
  test with the fixture built, before any constant is chosen. It also ends with
  `std::process::exit(0)` to beat its driver thread, which is worth replacing
  while someone is in there. It is the one name left in `WAIVED` in
  `crates/xtask/src/check_test_deadlines.rs`; deleting that name is the last step
  of fixing it, because the check fails on a waiver that no longer describes
  anything.

  The sizing pattern the fixed ones established: legs that shell out to the
  pinned OTP or Elixir toolchain take flat constants, because DREAM's build
  profile does not touch them, and legs that run BEAM code on DREAM's interpreter
  take `scaled` (in `crates/dreamvm-cli/tests/support/mod.rs`), sized from a
  debug measurement rather than from a release one divided by ten. Raise the cap
  with a scoped `.config/nextest.toml` override only where measurement says the
  work needs it.

- **Three PTY differentials carry a `timeout` backstop sized for a driver that
  is not theirs.** `run_driver` in
  `crates/dreamvm-cli/tests/dream_erl_jobcontrol_diff.rs` wraps every leg in one
  shared `timeout 150`, and its own comment says the 150 is there to clear the
  SIGSTOP/SIGCONT driver's raised `HARD_CAP` of 120. The other two drivers that
  helper runs self-cap at 50. So `sigwinch_resize_rewrap_matches_otp` and
  `ctrl_g_job_control_matches_otp` each budget 300s for legs their own drivers
  abandon after 50s, and both needed a scoped `.config/nextest.toml` cap that a
  per-driver backstop would have made unnecessary. Passing the backstop in as a
  parameter, sized per driver, is the same change `dream_socket_sendfile_diff.rs`
  already made for the same reason.

  What is missing before choosing the constants is a measurement of the legs
  themselves. None is recorded: the 150 was derived from a `HARD_CAP`, not from a
  run, and the sendfile incident is the standing warning against sizing an
  external `timeout` by arithmetic. It is a `SIGTERM`, so a leg that crosses it
  dies with no output and the failure reads as a broken engine rather than as a
  deadline. Measure each driver on an idle host and on a saturated one, in a
  debug build, before touching the constant. The same question applies to
  `exit_paths_restore_cooked_tty` (three legs at 130s) and to the two remsh
  differentials (two legs at 90s over drivers that self-cap at 55), which took
  scoped caps for the same reason.

- **`dream_plug_bandit_http_cycle_matches_oracle` builds the same `.beam` set
  twice.** It provisions and compiles the Plug/Bandit fixture with the pinned
  Elixir once for the oracle tree and again for the DREAM tree, and the test's
  own comment says why that is unnecessary: the compiled `.beam` set is
  VM-agnostic, which is the whole premise of running it on both engines. The two
  `mix compile` legs are the test's worst by a wide margin under contention --
  3.6s isolated, 150.1s on a saturated host -- so provisioning once and copying
  `_build` and `deps` into the second tree removes the two most expensive legs
  and most of the reason this test needs a 780s scoped cap at all. The cap and
  the per-leg budgets are sized for the shape it has now; both should shrink
  with the duplicate provision, and the scoped override in
  `.config/nextest.toml` should be re-derived rather than kept.

- **The pinned OTP has no classic SCTP on this host, so three differentials
  skip.** `netinet/sctp.h` and `libsctp` are not installed, so when mise built
  Erlang 29.0.5 from source the inet driver's configure left SCTP out.
  `gen_sctp:open()` answers `{error, eprotonosupport}` on the pinned OTP and
  `{ok, _}` on DREAM, and `socket:supports()` reports `sctp => false` there
  against `true` on DREAM, because `esock_supports_0` takes that key from
  `#if defined(HAVE_SCTP)` at configure time
  (`erts/emulator/nifs/common/prim_socket_nif.c`, tag `OTP-29.0.5`). The kernel
  is fine: the `sctp` module is loaded, `/proc/net/protocols` lists it, and
  `socket:open(inet, seqpacket, sctp)` succeeds on BOTH engines, since that path
  goes straight to `socket(2)` and never needed the header. So DREAM is a strict
  superset here and there is nothing to fix in DREAM.

  What it costs is coverage. `dream_gen_sctp_diff` now skips entirely,
  `dream_socket_sctp_caps_diff` compares only capability coherence and the
  protocol table, and `dream_inet_close_recv_diff` drops its four SCTP shapes
  and keeps its five UDP ones. All three print a notice naming this entry's
  cause and remedy, and the `gen_sctp` parity row records that its match was
  measured on a different host.

  The fix needs root, which no agent in this container has (`sudo` fails on the
  no-new-privileges flag), so it belongs to whoever administers the host:

      pacman -S lksctp-tools
      mise uninstall erlang@29.0.5 && mise install erlang@29.0.5

  Until that lands, a `gen_sctp` regression will not be caught by anything.

- **Remaining nested-Cargo test isolation.** Nextest already serializes
  generated static-catalog probes and copied generated-project builds. Audit
  remaining nested builds when touching them, including the threaded cargo test
  library path which does not use nextest groups. Apply one lock or isolated
  target only where the actual shared build state needs it; syntax and manifest
  tests do not need blanket serialization.

- **The five Phoenix probes are effectively uncovered across the agent pool.**
  `crates/dreamvm/tests/phase5_phoenix_boot.rs`, `phase6_3_liveview_mount.rs`,
  `session_cookie_round_trip.rs`, `phase6_endpoint_bind.rs` and
  `phase6_endpoint_bind_https.rs` need
  `acceptance/phoenix_app/_build/prod/lib/dream_acceptance/ebin/dream_acceptance.app`,
  which `just acceptance-fixtures` builds and which is gitignored and
  per-worktree. They now SKIP with a greppable notice when it is absent instead
  of passing vacuously, but that makes the gap visible rather than closing it:
  on a host with five worktrees only one had a `_build` tree at all, so a
  14 356-pass workspace sweep reported all five green while they asserted
  nothing. If these are meant to gate anything, the fixture needs a
  preflight-side prerequisite check like the pinned Erlang and Elixir ones,
  rather than existing by per-slot accident.
- **`just acceptance-fixtures` leaves no evidence of a partial run.** An
  interrupted invocation compiles the 18 dependencies, fails to compile the app
  under test, and leaves a tree that looks complete to anything checking the
  container - the only trace is a zero-byte `.mix/compile.lock`. That state
  produced five failures that read as a VM boot-ordering defect and cost two
  lanes an investigation each. The recipe could clean or re-drive on a stale
  lock.
- Add real differential fixtures for ring send/receive, gen_server ping-pong,
  alias reply/demonitor order, DOWN-before-reply, zero/finite/infinite timeouts,
  save-pointer signal conversion, priority ordering, and seq-trace propagation.
- Audit fixture tests that use `case Call of V -> V end` to force non-tail
  position; OTP 29 may fold it. Use arithmetic pins or another shape proven in
  the disassembly.
- Isolate or serialize embedded-runtime and live-OTP subprocess differentials
  under heavy parallel load. This includes the ignored `ct_run` oracles and the
  `dream_profiler_trace_diff` exit-flush race. Observed tripping at load average
  20 to 60 with several agent slots building: `dream_elixir_concurrency_diff`
  (a `Task.await` timeout arm; 108s under load against 70s alone),
  `check-sdk-consumer`'s `runtime_modes` and `elixir_reload_calls_rust_*`
  (5s call and 10s compile deadlines, both wall-clock), `dream_inet_recv_list_leak`
  (an RSS-growth assertion), the `calling-beam` example, and
  `dreamvm-sched`'s `fiber_treats_its_embedded_wire_pid_as_local`
  (`NodeIdentityCollision` from shared global state under `cargo test`, which
  nextest's process-per-test avoids). Each passes in isolation. Run them with
  `cargo test -- --ignored` or `just acceptance`, and periodically prove each
  ignore still masks contention rather than a product bug.
- Add loom harnesses for the cross-scheduler MPSC inbox, work-stealing deque,
  dist inbox sharding, `PortTable` notify race, `AsyncBifVmState`
  isolation, and migration FIFO flush. Follow ADR 0014 and use the
  `SocketDeliveryRegistry` harness as the template.
- Add a property differential xtask and expand proptest coverage for
  interpreter load/call soundness, ETS match-spec purity, GC reachability, and
  distribution ETF round trips. Add maintained `proper_statem`/`proper_fsm`
  package-level state-machine coverage.
- Run erlfuzz as a bounded background differential soak. Triage crashes and
  divergences as immediate bugs.
- Add a real-BEAM N>1 regression for an `erl_tracer` callback returning
  `remove` while a sibling requests tracee migration. Prove the module-tracer
  association and process flags clear together.
- Finish trace-session construction and identity parity: validate the name,
  tracer, and options accepted by `trace_session_create/3`; replace rank-based
  weak references with OTP's monotonic weak identity; make the strong slot
  behave as an Erlang reference; and include VM ownership explicitly rather
  than relying on process-wide unique IDs to keep handles from crossing VMs.
- Store `trace:system/3` monitor settings per trace session. The session-taking
  monitor BIFs now validate live handles, but their settings still share the
  VM's legacy monitor store.
- Migrate remaining local CLI test helpers when touching their callers. Shared
  tests/support already supplies self-cleaning TempDir and TempFile guards;
  the guard implementation itself is complete. Avoid a bulk mechanical rewrite.

- Add bounded ignored rebar3 differentials for `new`, Common Test pass/fail,
  release construction and boot, PTY interactive shell, cover, xref, and one
  locked online dependency. Reuse existing fixtures.
- Periodically run key suites with `+S {8,16,32}`; ordinary tests use
  `DEBUG_TEST_PIN=2`.
- Audit hard-coded subprocess timeouts and sleep-based races across CLI
  differentials. Extract a shared contention-aware helper if that removes the
  duplicated wall-cap logic.
- Give `dreamvm-host-runtime`'s `gen_server_hibernate` tests an isolated drop
  counter. `CACHE_DROPS` is a process-global `AtomicUsize`, and five tests in
  the binary each `store(0)` it and then assert an exact value while the test
  harness runs them concurrently on several threads. One test's reset lands
  inside another's measurement window, so a hibernation gets attributed to a
  service that must not have hibernated. It fails roughly four runs in six and
  the failing test rotates between `an_idle_service_sheds_its_working_set...`,
  `hibernate_after_never_means_never`, and
  `raw_hibernating_services_start_through_node`, which is what makes it read as
  a load flake rather than a test-isolation bug. Each test needs its own
  counter handed to its cache callback, not a shared static. The rotating
  failure also makes this expensive to leave: it trains readers to re-run
  rather than read. Note that `just preflight` cannot see it: nextest runs each
  test in its own process, so the static is not shared there and all six pass.
  It reproduces only under `cargo test`, which runs a binary's tests as threads
  in one process. That difference is worth remembering generally -- a
  shared-mutable-state bug in a test binary is invisible to the nextest path
  that preflight uses.
- Assert each oracle runner dispatches every committed row, so a misspelled
  or renamed `oracle_tag` cannot hide. The fail-fast half is already in place:
  every tag-dispatch runner (`dreamvm-bif-maps`, `dreamvm-code-server`,
  `dreamvm-persistent-term`, `dreamvm-process`, `dreamvm-port`,
  `dreamvm-bif-erlang/tests/{counters_,}oracle.rs`, and the application probe's
  exact tag-set match) now panics on an unrecognized tag/name or dispatches by
  `function`/`arity`, which cannot silently skip. The remaining slice is the
  dispatched-count assertion: a handful of runners (e.g. `dreamvm-code-server`,
  `dreamvm-bif-erlang`) track a `dispatched` counter but only log it, and the
  rest do not track one. Asserting `dispatched == entries.len() - documented
  skips` per runner closes the last hole, an entry that ships with no
  `oracle_tag` at all and is dropped by the dispatch helper's leading `?`.

### Remaining distribution spawn boundaries

The option-list receiver and cross-worker ordering obligations below are
independent of distributed spawn trace-token propagation.

- **A wire-level improper spawn `Opts` is unreachable from a conforming
  sender.** `dream_dist_spawn_opts_diff.rs` now drives the improper-tail and
  non-list shapes end to end and pins that both raise `badarg` in the CALLER
  and leave the peer in `nodes()`, matching OTP. That is as far as a released
  VM can go: OTP's sender walks the option list and ends with
  `if (!is_nil(list)) goto badarg;` (`dist.c:5971`), so no
  `DOP_SPAWN_REQUEST` carrying an improper `Opts` is ever built. The
  receiver's `badopt` arm therefore only defends against a non-conforming
  peer and stays unit-tested. Reaching it end to end needs a hand-built
  distribution controller (`erlang:setnode/2` plus `dist_ctrl_put_data`)
  emitting a frame no released VM produces -- worth building only alongside
  other malformed-frame receiver coverage, not for this arm alone.

- **erly's node does not auto-reply `badopt` to a bad spawn request.** The
  improper tail now reaches `SpawnOpts::improper_tail` instead of killing
  the connection, but `erly-node-blocking` / `erly-node-tokio` still surface
  `NodeEvent::SpawnRequest` to the host rather than refusing it themselves.
  OTP answers `spawn_reply` with `badopt` and never surfaces the request at
  all. Strictly better than the old connection death, so a parity gap rather
  than a regression. Needs its own design and tests in BOTH node crates,
  which is why it was not folded into the codec commit.

- **Evacuating a process can reorder its remote signals.** A process moved
  between workers can have earlier signals in the source worker's unpublished
  outbox while the destination publishes later ones, so the two reach the
  coordinator out of production order (already true for two plain sends).
  No setup is lost: the drive filters nothing by liveness, so a LINK or MONITOR
  queued before the move still reaches the wire. Only the order can break. The
  fix is for the evacuation source step to publish its distribution outbox
  before it mints the move acknowledgement. That needs a seam from the
  scheduler to the node's worker service (publication belongs to the node, not
  `dreamvm-sched`), so it is not a local change. Test first: a process that sends
  to a remote peer, is evacuated mid-slice sequence, and sends again, with the
  peer asserting arrival order.

- **One outbound head blocks every peer.** The node-global outbound head makes
  a control for peer C wait behind an earlier large send to peer B. OTP keeps
  one queue per connection. The production-ordered claim stamps every signal,
  so splitting the ingress into per-peer lanes keeps each peer's order exact
  while removing the cross-peer wait. Do it when a mixed-peer workload shows
  the head-of-line latency; measure with the node send-path benchmark.

## v0.9 and pre-1.0 work

- **Path-qualified compiler terminals.** The IR analyzer intentionally rejects
  the real `native_spawn_contract:native_graph_contract/1` shared literal
  failure terminal reached with different trimmed Y-frame extents. Ordinary
  C1 bytecode and native graph execution do not consume compiler analysis.
  Extend the IR/C5 continuation only when its consumer can retain each incoming
  frame, collector roots, and exception transfer without publishing partial
  facts. The existing real fixture test pins the typed rejection until that
  contract is complete; see the [IR scope](../crates/dreamvm-ir.md).

- **Boot startup follow-through.** The quiet-host comparison supports the exact
  202-entry Stored archive default and rejects BootImage activation. Production
  now leaves the image detached. Remove dormant production producer/carriage
  when its diagnostic consumers are understood, or redesign only with new
  evidence. Check ordinary build-script and generated-project artifact absence,
  bundle/OUT_DIR size, and build cost; retain raw-BEAM fallback and any useful
  diagnostic contract. [Boot archives and startup](../design/boot-startup.md),
  ADR 0039, and the crate scopes own the artifact and admission contract.
- **Public AOT workflow, conditional.** Activate only for a concrete runtime or
  packaging need with a supported target, exact generation and lifecycle,
  observability, fallback, and measured user benefit. Private object emission
  and inspection already exist. The [AOT design](../design/native/aot-compilation.md)
  and [conditional portfolio](../plans/runtime-architecture-continuation.md#public-aot-and-boot-work)
  own the contract; do not treat the completed private compiler as a new program.
- **Deployment targets.** Design WASM, embedded, and unikernel targets when the
  beyond-BEAM program starts. They are parked, not declined.
- **Distribution serve loop.** Extract the duplicated daemon
  `serve_on_demand_dist_step` only with LiveView and multi-node Phoenix
  acceptance coverage for ordering and lifecycle.
- **Boot completion.** Replace the boot driver's growing retry-on-`Drained`
  list with one predicate for processes waiting on unresolved external
  conditions.
- **Crate organization.** Finish the physical `dreamvm-sched` split after the
  native-process boundary establishes process-kernel and BEAM-engine
  ownership. Audit `dreamvm-etf` versus `erly-etf` per export when distribution
  work next touches it.
- **Dependency planning.** Build a dependency DAG before another large
  substrate program if sequencing becomes the bottleneck.
- **Outcome and dispatch cleanup.** Split `ProcessBifCtx` field ownership and
  simplify interception through actual lexical calls and runtime effects.
  Keep resumable state with its process owner. Introduce declarative tables
  only when they make the current dispatch easier to read or cheaper; the
  retired owning Env interface is not the target.
- **Scheduling-policy surface.** Review unused policy generality when it
  complicates a current consumer. LatencyPolicy is the ordinary production
  specialization; preserve useful test or embedding boundaries rather than
  requiring another production policy merely to justify an abstraction.
- **Interpreter decomposition.** Extract only coherent ownership seams such as
  a process-execution kernel. Moving match arms between files is not a useful
  split.
- **Binary accumulators that stay reachable.** Re-profile append while older
  prefixes remain live in the same process. The historical shape recopied the
  buffer and diverged in referenced-byte-size behavior. Investigate current
  BinaryLease ownership, writable capacity, and pinning at the copy boundary;
  C1 is already production and no longer blocks this work. Preserve immutable
  visible prefixes, cross-process ownership, referenced-size semantics, and
  final release. Compare with the existing safe common-accumulator path before
  adding a new representation or unsafe scope. The
  [term scope](../crates/dreamvm-term.md) and
  [operation-cost design](../design/runtime-operation-costs.md) own the boundary.

## Triggered work

These items have an explicit dependency, workload, or measurement trigger.
They are not permission to leave an observable pinned-OTP success unimplemented.

A dependency/workload/measurement trigger is legitimate **only for performance
work**; it is never a valid deferral for OTP-parity surface. ADR 0005 bans
consumer-gating: "No internal consumer yet" and "we'll get to it later" are not
valid deferral reasons. Parity gaps against the pinned OTP belong in
`docs/reference/otp-parity-gaps.md` (as ADDRESS or VERIFY), not here -- do not file a
missing OTP behaviour under this section behind a "when a workload needs it"
trigger.

- **SLH-DSA.** Add the 12 FIPS 205 families when a stable safe Rust backend is
  available. Do not add raw `openssl-sys` FFI solely for this surface.
- **Native authoring diagnostics and advisory costs.** Preserve application
  callbacks under the [process contract](../design/process/rust-beam-process-convergence.md).
  Improve the smallest public examples and argument/result diagnostics when
  that consumer exposes actual friction.
  The lexical macro performs no automatic typed conversion, and selected
  Encode is fallible; do not carry the retired infallible-encoder assumption.
  Preserve public MFA, argument position, Rust type, and codec-path detail where
  useful, without changing OTP or Rustler error semantics.
  Declaration census inspection remains available; a renewed advisory
  measurement subject needs real process context rather than the deleted raw
  callback engine. Bind observations to exact executable/inventory identity,
  checked samples, and an input axis; never infer reductions from instructions.
  The [BIF authoring design](../design/native/bif-authoring-ergonomics.md)
  and [measurement runbook](../perf/native-cost-calibration.md) own the boundary.
- **Reviewed cost artifacts, paused.** Reopen for one concrete BIF family with
  source-backed scheduler semantics and an artifact/review owner. Review the
  CRC32 descriptor baseline separately from continuation byte-work, then audit
  list, map, ETS, or other variable families before choosing a replacement.
  An affine model must define its observable size and trap/continuation bounds
  without double charging. Type/sample descriptors, explicit sidecar cases,
  controlled size sweeps, and deterministic generation may serve that family;
  they are not a universal automation prerequisite.
  Before a nonempty overlay, settle identity/schema/checksums, exact executable
  and semantic matching, per-entry provenance, explicit-source precedence,
  review/distribution/override policy, and stale/ineligible/failure behavior.
  Reports distinguish evidence from resolved policy and its charge owner.
  Keep reviewed rows stable and migrate one family with focused fairness,
  preemption, reduction-growth, trap, continuation, and pinned-OTP proof.
  Dirty, Rustler, indeterminate, and body/intercept-owned work remain outside
  default-descriptor replacement. Physical evidence does not prescribe policy.
- **Dispatch and trace instrumentation.** Use current generation-bound
  dispatch and observability owners. Measure trace-gate cost before adding slot
  swapping or trampolines for counting or tiering; the retired Gate-2 sequence
  is not a prerequisite.
- **Region type summaries.** During the term-model message-copy work, measure
  pure-data traffic before adding `has_pids`/`has_refs`/`pure_data` region bits.
- **Hot-path locks.** Audit remaining `RwLock` reads when a profile identifies
  them; compare with the append-only atom store, export-cache seqlock, and
  `arc_swap` module snapshots.
- **IR specialization.** Count type tests which verified compiler facts can
  remove in a real workload. Keep a simple justified improvement even when its
  gain is small; a larger specialization system needs measured value that pays
  for its complexity. Observed types still require guards and exact fallback.
- **Boot snapshots.** Reopen only through the
  [checkpoint and restore research contract](../design/future/checkpoint-restore.md),
  after the OS-image ladder proves a concrete workload and lifecycle. Tooling,
  serverless/unikernel, and fork-per-test consumers must share that contract;
  do not create a separate test-only format.
- **Compiled eval cache.** When short-lived tooling work resumes, evaluate an
  on-disk `erl -eval` cache keyed by expression and DREAM version.
- **Sandboxed WASM NIFs.** Share the v0.9 WASM deployment design if either
  deployment or untrusted native extension work activates.
- **Older-toolchain support, conditional.** Canonical stamps and coordinated
  regeneration already exist. A real older-version requirement needs an
  independently resolved peer toolchain, its own corpus, a live differential
  matrix, and explicit known differences. Keep opcode support additive,
  version-sensitive trust gates and sidecar metadata explicit, and the pin
  injectable. Swapping an N-1 stdlib archive alone does not establish
  compatibility; select the actual supported composition before building it.

- **Compact scalar families.** Measure current float/bignum descriptor and
  projection cost before comparing inline storage. The
  [remaining-family portfolio](../plans/runtime-architecture-continuation.md#remaining-term-family-representation-work)
  owns this work under inert C1 values; the retired owning-Term boxing model
  is not the implementation target.
- **Debug heap estimates.** Revisit large atom-keyed-map
  `erts_debug:flat_size/1` only for a real consumer. OTP's internal atom-index
  HAMT geometry is not portable; DREAM currently returns a documented
  flatmap-shaped lower bound.
- **Distribution link-insert race.** Revisit if DREAM's infallible
  `dist_links.insert` changes; OTP can send `link_exit_noconnection` when its
  insertion fails during disconnect.
- **Per-BIF allocation budgets.** Add only for a concrete single-tenant
  resilience need. OTP also allows a large BIF allocation to run until its own
  allocation point. See `reduction-cost-model.md`.
- **JSON map ordering.** Revisit atom-keyed map encoding only for a consumer;
  DREAM's term order differs from OTP's non-portable atom-table order. Binary
  and integer keys already match.
- **Native maps fast paths.** Restore native higher-order map iterators only if
  a measurement shows a need; `maps.beam` works today.
- **Native coverage counters.** Add per-line `code:get_coverage` counters if
  real tooling observes the native path. The form-patch fallback currently
  serves Mix and rebar3 cover.
- **Native pg acceptor oracle.** Revive the formal wire oracle only if the
  deliberately unwired native `PgHostBifDispatch` returns. Working `pg.beam`
  behavior already has cross-node coverage.
- **Mnesia loopback heal.** Investigate EPMD-pinned rejoin timing or tighten the
  self-skip if the ignored
  `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` test must
  run on this host. The non-heal two-node and fragmented-table path
  `two_node_mnesia_frag_distributes_matching_otp` are covered; see
  [`mnesia.md`](../design/otp-surface/mnesia.md).
- **Common Test distributed/event breadth.** Core and deep/discovery suites,
  hooks, nested parallel groups, `save_config`, skip behavior, cover, the
  `event_handler` stream, `?CT_PEER()`, and `ct_master:run/1` are
  differential-tested. Add broader event-handler, shell/vts, and soak
  coverage.
- **OOM hook.** Enable the existing infrastructure when Rust's
  `alloc_error_hook` is stable.
- **Oracle-format crate.** Split the committed-TOML parser/assert core from
  `dreamvm-test` when an out-of-tree consumer would otherwise pull fixtures.
- **`dreamvm-types`.** Move the tier-2 preparation crate to the `tier2-prep`
  branch and remove it from main. Reintroduce it only when JIT tier 2 is active
  and after a new ADR.
- **JIT Y-stack.** Port the model only if the JIT grows cross-catch unwinding.
- **IR move elimination.** Reopen only if
  `safe_move_elimination_opportunities_are_zero_on_the_real_corpus` becomes
  nonzero. ADR 0018 records why current erlc output has no safe opportunity.
- **Dispatch encoding.** Do not retry superinstructions or threaded dispatch
  without new evidence; both regressed under the experiments recorded in the
  interpreter scope and
  [`threaded-dispatch-feasibility.md`](../design/jit/threaded-dispatch-feasibility.md).
- **X-register extent cost.** Measure current spawn latency, parked-state
  density, and actual register extents before changing bank or spill storage.
  Earlier memory-trigger verdicts came from a retired representation. The
  [conditional portfolio](../plans/runtime-architecture-continuation.md#running-bank-and-compact-spill-policy)
  owns physical alternatives and their root/lifetime contracts.

- **ETS backends.** Consider CATree only under measured concurrent ETS
  contention, and decentralized counters only under measured counter
  contention.
- **Atom table reads.** Consider a lock-free read path only when atom-intern
  throughput appears in profiles.
- **VM-created atom accounting.** Route fixed atoms through VM admission when a
  higher-layer construction API can carry the VM handle without a global
  current-VM fallback.
- **Repeated-VM atom growth.** Before advertising indefinite creation of VMs
  with disjoint atom sets, define a host admission policy and observable
  aggregate usage. Process-wide canonical indices cannot be recycled safely.
- **TLS resumption.** Add it for a high-connection-rate deployment.
- **Scheduler scaling.** Revisit the acceptor-pool mutex after load
  characterization and per-scheduler GC after scheduler policies genuinely
  differ.
- **Load representation.** Add streaming/mmap BEAM loading only when load time
  appears in benchmarks; change `SelectVal` storage only with Criterion data.
- **Executable wrappers.** Add a tiny wrapper fallback to `dreamvm link` when a
  target filesystem cannot use symlinks.
- **Dialyzer PLT time.** Attribute full-PLT work through current compiler,
  interpreter, and native products. It is a complete-workload performance row,
  not a reason to restore the retired Gate-2 executor.

- **Multi-tenant primitives.** Design atom partitions, ETS quotas, reduction
  budgets, sandboxing, and audit logs only for a concrete multi-tenant target.
  Current in-process DREAM is single-tenant.
- **Adversarial bytecode.** Harden for hostile input when production accepts
  untrusted BEAM files. Accidental malformed-input resilience remains required
  now; hostile-tenant isolation needs a separate process boundary.
- **wxErlang.** Design a deliberate feature-gated runtime integration for the
  generated `wxe` surface and its wxWidgets/display dependencies. This remains
  large host-gated work; it is not deferred until a product consumer appears.

## North star: erly NodeSubstrate convergence

- Converge DREAM's VM substrate with erly's OTP service hosts on the
  `NodeSubstrate` seam after 1.0. ADR 0011,
  [`erly-boundary.md`](../stewardship/erly-boundary.md), and the
  [`dreamvm-node-substrate` scope](../crates/dreamvm-node-substrate.md) own the
  boundary.
- Wire the existing `dreamvm-code-server-cluster` two-phase state machine to a
  real three-node driver: register `CODE_SERVER_CLUSTER_NAME`, preload the
  candidate, route matching inbound `REG_SEND` events to `ClusterReload`,
  execute broadcast/commit/rollback actions, and expose a version query. The
  ignored `rolling_upgrade_live_cluster` test and the crate scope name the
  acceptance shape. This is an additive cluster-wide atomic reload; OTP parity
  remains per-node load plus `sync_nodes`.
  - Add the coordinator-side prepare timeout when wiring that driver. The
    participant side already has its bounded-prepare net (`Phase::Prepared`
    carries a `deadline`; `tick` self-aborts past it), but `Phase::Coordinating`
    has no deadline and `tick` has no coordinator arm, so a participant that is
    alive-but-silent, or a dropped `prepared` reply with no accompanying
    nodedown, parks the coordinator in `Coordinating` forever. Recommended
    shape: a `coordinate_timeout` in `ClusterReloadConfig`, a `deadline` on
    `Phase::Coordinating` set from `now` in `begin_coordinating` (threading a
    monotonic `now` into `submit`/`submit_rollback`, which today take no clock),
    and a `tick` arm that presumed-aborts on the deadline by broadcasting `Abort`
    plus `Rollback` -- the exact action the `on_nodedown` expected-node path
    already emits, and safe because no `Commit` is broadcast before all-prepared,
    so no participant can have committed. Two decisions must be settled against
    the real driver rather than guessed here: the default timeout value and its
    ordering against the participant `prepare_timeout` (the coordinator should
    abort at or before the participants self-abort), and whether a coordinator
    timeout presumed-aborts, retries, or commits the survivors -- the same
    partition-recovery axis already deferred at `on_nodedown`. Pre-consumer:
    this lands with the driver wiring, not before.
  - Settle the in-doubt participant before the driver lands. A participant that
    voted `prepared` may not discard its staging on its own: `tick` past
    `prepare_timeout` and `on_nodedown` of its coordinator both roll back and
    return to `Idle`, so a `Commit` that the coordinator already broadcast (it
    goes `Idle` at the moment it broadcasts) is dropped by `take_prepared_for`
    and the cluster silently splits across versions. Presumed abort is safe only
    on the coordinator side, before any `Commit` exists. Proposed shape: replace
    the unilateral `Rollback` with an in-doubt phase that asks the coordinator
    (or the peers) for the decision on reconnect, aborting only when some
    participant is known not to have prepared. If slot-hostage concerns keep the
    unilateral abort, the minimum is to remember the self-aborted
    `(update_id, coordinator)` so a later matching `Commit` becomes a loud
    divergence action, and to have the coordinator collect commit acks. The unit
    test `same_id_prepare_replay_is_idempotent_and_does_not_reset_the_deadline`
    and the integration test `commit_after_self_abort_is_ignored` currently
    enshrine the silent drop and change with this work.

## Permanent non-goals

Changing these boundaries requires a fresh ADR and a real trigger.

- Reproducing OTP's undefined map or ETS iteration order. Normalize those
  results in differential tests; DREAM's stable order is acceptable.
- A DREAM-specific OpenTelemetry surface. Standard BEAM handlers still fire.
- C NIF ABI compatibility. Curated Rust implementations are the strategy under
  ADR 0025.
- Reimplementing every OTP module. Load OTP BEAM code and add native paths only
  where measured.
- Proprietary `mFn:M:F/A` VM extension hooks.

## Recurring maintenance and research

- `mise-dream/README.md` still describes a 0.4.0-era layout with best-effort
  symlinks to the system `run_erl`, `to_erl`, and `erl_call`. DREAM now ships
  its own entries for all three and `dreamvm link` installs them, so the file
  contradicts current behaviour. It sits outside the documentation ladder, so
  neither `check-doc-links` nor `check-doc-style` looks at it.
- Fold `docs/design/scheduler/sched-decomposition.md` and
  `scheduler-environment-decomposition.md` into `multi-scheduler-runtime.md`.
  Preserve their current environment, lock-order, and ownership contracts and
  update inbound links when consolidating. Their former counts and no-reference
  claim are obsolete.
- Backfill current Status headers where design pages still lack one. Recount
  from the current tree; copied inventory totals are not a task. Consider a
  checker only if maintaining the distinction is actually error-prone.

- Extend the source-only check-doc-links to validate Markdown destinations,
  heading anchors (including explicit HTML IDs), and reachability from
  docs/README.md. Include added files and handle unstaged deletions rather than
  failing to read removed tracked paths. Keep generated indexes current.
  Reuse a small checker; no new documentation framework is needed.

- `examples/interop-testing/fixtures/factorial-oracle.toml` still records
  `otp_version = "29.0.1"`; it was not regenerated when the pin moved to
  29.0.5. The values are patch-stable so no test is wrong, but the provenance
  no longer matches the pin, and `cargo xtask check-version-stamps` does not
  cover example oracles. Regenerate it and decide whether example oracles
  belong in the stamp check.
- Re-baseline compiler throughput against the current pinned Elixir and matched
  inputs. Attribute type inference with per-module profile output where useful.
  Evaluate interpreted module compilation only for a concrete fixture or
  assembly cost, including stacktrace and fun-arity tradeoffs. Do not retain
  the old Elixir 1.20.2 upgrade as an unfinished version change.

- Add source/provenance drift detection for the Elixir LiveView adapter and
  test-clock fixtures, extending the current .erl/.S fixture mechanism to .ex.
  Their builder-specific path normalization already exists. Continue using
  normalize-fixture-paths after regeneration; do not repeat that completed
  implementation.

- On every OTP bump, run `cargo xtask bif-gap-sweep`, update
  `INTERP_DISPATCH_BIFS` if intercepts changed, and recheck
  `process_info`, `statistics`, `port_info`, and `system_info` keys.
- Watch `../erly` for drift. Make minimal DREAM-side accommodations and route
  erly defects to the erly workspace.
- When the current plan and concrete queue are thin, investigate one of:

  - stdlib coverage against pinned `erts/preloaded`, `stdlib`, and `kernel`;
  - first-day Mix flows: `mix new`, `deps.get`, IEx, tests, and releases;
  - `observer_cli`, `dbg`, `recon`, and `fprof` smoke tests;
  - Phoenix Channels, Postgres/Ecto, Presence churn, and file reload;
  - an OTP-version-bump dry run;
  - a measured workload under `docs/perf/`;
  - rolling release, partition/heal, application drain, and dynamic membership;
  - direct rebar3 `new`, Common Test, release, shell, and dependency tests;
  - representative Dialyzer and Typer PLTs;
  - distributed and hooked Common Test suites;
  - bounded Phoenix soak and structured reporting;
  - a pre-1.0 migration-documentation smoke test.

- **`dreamvm-bif-asn1` BER document boundary.** `ber_document` is a
  `#[doc(hidden)] pub mod` documented as shared with same-layer consumers, but
  no crate outside bif-asn1 uses it, and about a dozen accessors (`source`,
  `node`, `rest_range`, `class`, `number`, `tag_encoding`, `length_encoding`,
  `tag_range`, `length_range`, `source_range`, `end_of_contents_range`) have
  only the integration test `tests/ber_document_contract.rs` as a caller.
  Demote the module to private, move that contract test in-crate, and delete
  the accessors whose facts the test can read through `decode()`; reword the
  scope doc to drop the consumer claim. Needs the test rewritten rather than
  weakened, so it is not a drive-by.

- **A call into a module whose first load is inside its `on_load` hook.** OTP
  suspends the caller until the hook decides: it then runs the new code when the
  hook returns `ok`, and gets `undef` when it fails. DREAM answers `undef`
  at once, so the call is lost even when the hook succeeds. Reproduce with
  `code:load_binary/3` of a module whose hook blocks, and a second process
  calling `Mod:f()` meanwhile; the upgrade form (an older generation already
  current) already matches. Fix in the call path's `Absent` handling for a
  module with a pending candidate and no current generation: park the caller on
  the candidate's decision, then resolve again. A differential for the first-load
  form belongs next to `dream_remote_call_code_change_diff.rs`.
