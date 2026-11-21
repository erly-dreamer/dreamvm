# Performance leads to measure

This is a short queue for plausible implementation improvements that do not yet
have enough evidence to schedule. It is not a campaign log. Current baselines
live in [status.md](status.md), durable work lives in
[the project backlog](../process/backlog.md), and completed investigations live
under [experiments/](experiments/).

Use a lead only after checking the current producer and consumer. Start with a
small real workload and its output; add a profile or temporary census when the
owner is unclear. Measure the candidate on relevant controls before expanding
implementation or validation. The [performance plan](../plans/otp-performance-gap-closure.md)
owns retention and integrated acceptance.

## `pg` throughput

OTP's own `pg.beam` serves every `pg` scope, including the kernel's default one
and distributed groups; the native Rust `pg` service that used to override its
host arities was deleted so that `pg.beam` is the only authority. Measure
`pg:join/3`, `pg:get_members/2` and membership notification throughput in the
performance phase against the pinned OTP. A real gap would have to justify a
native `pg` under ADR 0051 as the selected authority, not as a second
implementation beside `pg.beam`.

## Atom-table UTF-8 length checks

`dreamvm-atom-table/src/lib.rs::AtomTable::intern` and `existing` count every
name's Unicode codepoints before lookup, including short already-admitted
names. A valid Rust string of at most 255 bytes necessarily fits the
255-codepoint cap. The canonical `erly-symbols` string constructor already
uses a byte-length guard before counting. This is a verified medium-priority
per-call cost on admission and read-only lookups, including scheduler `whereis`
and native atom operations; net performance of adding a branch is unmeasured.

Candidate: count only when `name.len() > 255`. Keep `intern`'s full character
count inside that branch so `NameTooLong.len` remains exact, and use the
corresponding short-circuit predicate in `existing`. Preserve acceptance of
255 multibyte codepoints even when their byte length exceeds 255, and reject
256 codepoints with no table mutation.

Use the crate's `intern_existing/4096` and `existing_lookup/4096` benchmarks,
extended with very short names, 255-byte names, valid longer multibyte names,
and invalid over-cap names. Include populated tables and threaded lookups.
Freeze the candidate and a crate-owned fixed-work harness before measurement;
compare matched release A/A, then at least seven pinned interleaved A/B runs,
reporting median instructions, cycles and CPU time. Check both eliminated
scans and branch overhead on short names. Adopt a faster or equal and clearer
result; record a measured rejection in the owning performance ledger otherwise.
This candidate has not been compared against current code and is not rejected.

## Compile throughput

Compiling an Erlang module in DREAM executes about 24 times the reductions of
OTP and costs about 1,850 instructions per reduction. The
[measurement](runs/compile-throughput-operation-costs-2026-10-18.md) attributes
the gap to compound-key map and set lookups, allocation, non-local calls, the
native-BIF boundary, X-register clearing and one unattributed large copy, and
ranks six leads with their source locations. None is implemented or rejected.

## Native argument and result ownership

Inspect the current lexical callback, decode, promotion, and result boundary
for repeated ownership or conversion work. C1 retired the old owned-Term
argument wrapper; that old clone count is not a current attribution. Scope
reuse and borrowed inputs help only when sources remain valid and results have
exact independent ownership before the call ends.

Measure a real callback and representative argument/result shapes. Preserve
aliases, failure, collection, suspension, and Rust-owned lifetimes. Do not make
the public API harder to use solely to remove an unmeasured clone.

## Hash-backed ETS cursor walks

`next` and `prev` over hash-backed ETS tables scan the table to find the next
key. Repeating that operation for a full traversal can turn one walk into
quadratic work. Add an ETS or QLC subsystem row before choosing an index.

Any replacement must preserve the table's continuation semantics while keys
are inserted and removed. A faster benchmark with different traversal behavior
is not a valid result.

## Capacity for general binary construction

The general `bs_create_bin` path starts with an empty `BinaryBuilder`, while
`bs_init_writable` and private append paths already carry useful capacity or an
existing buffer. Pre-sizing the general builder might remove reallocations for
large, multi-segment binaries.

Profile a real binary-construction workload first. Size operands are dynamic,
and pre-evaluating them must not change error precedence, segment evaluation
order, or `system_limit` behavior. This is not a mechanical `with_capacity`
change.

## `binary:copy/2` large-result stall in one assembled shape

The Rustler-through-DREAM ported-NIF executable did not complete
`binary:copy(<<104, 1>>, 2048)` within ten seconds, while a count of 1025
completed with process startup in about half a second. The hand-DREAM ported
executable completed the 2048 case in about the same time. This was isolated
while building the default-unbounded ETF oracle: Rustler safe/trusted decoding
of the already-built 2048-level input completed quickly, so the observation is
not evidence of a decoder regression.

Reproduce this outside the fixture and profile the 4096-byte result boundary
before scheduling work. Compare the two assembly shapes and nearby input
lengths; preserve OTP byte-exact results and error behavior. The ETF oracle
uses a compile-time binary literal so this separate construction lead cannot
mask decoder parity.

## Captured closure sharing across repeated sends

Compare construction, never-sent closures, and repeated or multi-hop delivery
using current typed fun descriptors and canonical Fragment ownership. Captured
roots, same-VM provenance, callable identity, and invocation-time generation
leases must remain exact. Retaining immutable backing may reduce copying while
increasing escaped-subterm retention; measure both effects.

The old environment of owning Terms and boxed-allocation generation ledger are
retired C1 implementations. Profile current cold records, manifests, and
construction resources instead of reinstating their accounting or clone paths.

## Large binaries in shell `-eval` expressions

A `lists:foreach` or list comprehension in an `erl -eval` expression that sends
a 64 KiB binary held in an `erl_eval` binding costs about 13 ms per send in a
release build and about 4 CPU seconds for 200 sends. The same loop as a compiled
module, over the same distribution path, costs about 0.39 ms per send. The
`perf` profile of the slow form is term and region validation, not
distribution or any wait: `validate_binary_window_with_lease`,
`resume_lexical_scalar_pair`, `LiveRegionSemanticSource::word_value`,
`resolve_route_key`. The binary is carried through `erl_eval` bindings and
closures on each iteration.

Reproduce with a compiled and an `-eval` form of the same send loop at
`binary:copy(<<1>>, 65536)` and read the profile of the difference; the first
question is why a binary reachable from a closure environment is revalidated
per word rather than per window. This is probably the same per-word validation
that the selected-arm perf review already attributes to compound term copies,
so check that owner first.

## Cold module loading

The maintained subsystem rig has no row for cold file, archive, and module
loading. Older profiles implicated loading, disassembly, and lowering, but they
predate later loader work and are not a current optimization basis. Add the
missing row described in [subsystem-measurements.md](subsystem-measurements.md)
before selecting a loader change.

## Streaming `zstd` zero-copy input lending and sub-binary remainder

Every `compress_stream_nif` and `decompress_stream_nif` step in
`dreamvm-bif-zstd` currently copies the entire remaining input twice: once into
an owned `Vec<u8>` via `ByteCollector::copy_slice` (`selected.rs`), and again
into `CodecOutcome::ContinueRem { remainder: input[in_pos..].to_vec(), .. }`
(`backend.rs`) when the ~128 KiB output buffer fills before exhausting input,
yielding $O(S^2 / 128\text{ KiB})$ total copy bytes across a large payload. C
BEAM inspects the input zero-copy via `enif_inspect_binary` and returns the
unconsumed suffix with `enif_make_sub_binary`. Lending the resident slice for
the synchronous codec step via `YieldingResumeContext::with_binary_window` and
returning a retained sub-binary range over the input root would eliminate both
per-step copies. Measure with a fixed-work benchmark driving `drive_stream` over
an 8–16 MiB incompressible input, comparing `instructions:u`, `cycles:u`, CPU
time, and allocation bytes while verifying byte-for-byte parity with
`zstd_diff`.

## Ordered ETS slot rank navigation and fixation-exit precheck

Two `dreamvm-ets` registry operations do linear work where retained metadata can
bound or skip it:

- `begin_slot` (`crates/dreamvm-ets/src/selected_registry.rs`) starts an ordered
  cursor at the first node with `skip = slot`, advancing and cloning every
  preceding row even though each immutable AVL node in `selected_ordered_store`
  retains subtree `key_count`. A rank-directed initializer using `key_count`
  would reach slot $k$ in $O(\log N)$ while preserving the frozen root, physical
  path seat, terminal coordinate, and bounded edge-work charging.
- `advance_fixation_exit` (`crates/dreamvm-ets/src/selected_registry.rs`)
  prepares a `release_all` receipt for every table with `metadata.fixation.total
  > 0`, allocating a replacement `processes` vector and cloning every other
  fixer PID even when the exiting process is absent from the fixer list. Adding
  a bounded revision-qualified presence check before allocating the replacement
  vector would turn non-fixer exits into allocation-free no-ops.

Compare matched release A/A and seven pinned interleaved A/B runs across small
and large ordered tables and fixation lists, reporting `instructions:u`,
`cycles:u`, CPU time, and allocation/clone counts.

## Exact `ac_tab` host queries via hash key route

`begin_ac_tab_host_query` (`crates/dreamvm-ets/src/selected_registry.rs`) knows
the exact two-atom (`{application_master, App}`) or three-atom (`{env, App,
Key}`) lookup key, but opens a full table object cursor and scans earlier rows.
For the standard `ac_tab` hash table with `keypos = 1`, hashing the fixed atom
tuple with the canonical exact-key stream and querying the immutable hash
snapshot directly (falling back to the scan only for non-default keypos or table
layouts) would bound `is_application_running` and `application_env_value` to
collision candidates. Measure on boot and repeated environment queries across
small and large `ac_tab` tables.

## ETS and trace match-specification compiler and evaluator scaling

Five scaling paths in `crates/dreamvm-ets/src/selected_trace_match.rs` and
`selected_match_spec_test.rs` warrant targeted measurement before changing their
state machines:

- **Incremental scratch reservation (`reserve_vec` / `reserve_evaluation_vec`):**
  `SourceIndexBuilder` and the evaluator call `try_reserve_exact(required -
  values.len())` as they grow `nodes`, `edges`, `paths`, and `recipes` one item
  at a time. Fallible amortized growth bounded by the existing correctness caps
  trades spare retained capacity for fewer allocator calls and copies.
- **Descending sparse variable label sorting:** newly seen sparse ETS variable
  labels are insertion-sorted one swap per charged step (`ets_label_sort_next`),
  taking $O(V^2)$ swaps for $V$ descending labels. Interning into stable slots
  and sorting a label-to-slot view once in $O(V \log V)$ would bound worst-case
  compile work.
- **Wide tuple sibling probes in `InternPath`:** positional children prepend to
  their parent's `first_child` list and probe prior siblings linearly on first
  visitation, taking $O(W^2)$ probes on a $W$-element tuple pattern. Compare a
  parent-qualified positional child directory against the current linked list on
  both narrow and wide tuple heads.
- **Program literal reader prefix scan (`literal_cursor`):** each literal cursor
  restarts `OwnedTermVisitCursor` at node 0 and discards events until reaching
  the target ordinal. Following the indexed parent/child route before streaming
  the literal subtree would avoid quadratic prefix walks on specs with many
  literals or large early binaries.
- **`erlang:match_spec_test/3` source index reuse:** `SelectedMatchSpecLintReport`
  already constructs `SourceIndexBuilder` for the full source, and transferring
  that validated structural index into `SelectedTraceMatchCompileWorkspace`
  would avoid indexing and retaining the source tree twice on opt-in test calls.

## Host runtime future boxing, process-home RPIT, and PG member-death query

Three `dreamvm-host-runtime` leads involve future-size or cross-repo trade-offs
that require measurement before adoption:

- **Inline `AccountedFuture` with `pin-project-lite` (`supervise.rs`):**
  `AccountedFuture` currently boxes its inner future (`Option<Pin<Box<F>>>`) so
  `Drop` can enter the accounting scope before dropping `F`, even when
  `runtime.spawn` already provides stable task storage. Using `pin-project-lite`
  `PinnedDrop` with `Pin::set(None)` (and boxing only at
  `ExternalScopeCompletion`) removes the inner box, but can enlarge the outer
  future past Tokio's `BOX_FUTURE_THRESHOLD`. Compare net allocations, task
  sizes, and `instructions:u`/`cycles:u`/CPU across immediate and deferred
  typed-service calls.
- **Return-position `impl Future` on `ProcessHome::spawn_leased` (`node.rs`):**
  `ProcessHome` is sealed and dispatched statically through generic `H`, so
  returning `impl Future<Output = Result<ChildReceipt, SpawnError>> + Send + 'a`
  instead of `Pin<Box<dyn Future<...>>>` removes one erasure box per child
  spawn while enlarging the caller future. Measure spawn CPU, enclosing future
  byte size, and net allocations across async, thread, and fiber spawns.

## Classic listener accept queue container (`Vec` vs `VecDeque`)

`close_classic_accept_operations` (`crates/dreamvm-port/src/table/close.rs`)
removes live `PendingClassicAsyncAccept` entries from the front of
`ClassicListenerAccepts::operations` (`Vec`) with `remove(index)` while
advancing past cancelled callers, shifting remaining elements quadratically when
closing a listener with many queued accepts. Switching `operations` to
`VecDeque` makes front removal $O(1)$ while preserving FIFO completion and
cancelled-caller rollback order, at the cost of one extra ring-buffer head/tail
coordinate per classic listener. Compare listener accept throughput and close
instructions/moved bytes at 1, 64, and 4,096 queued accepts.

## Native statepoint plan compilation and lookup tables

Three `dreamvm-native-statepoint` leads trade small-plan setup or branch work
against asymptotic improvements on larger plans:

- **Integer recursion parent slot table (`integer_recursion_parents.rs`):**
  scanning parent call edges per instruction offset can be replaced with a
  pre-indexed slot lookup table once functions exceed a small block count.
- **Term-control read-span binary search (`term_control.rs`):**
  `self.read_spans.iter().find(|span| span.start == start)` scans a strictly
  sorted span slice linearly; compare `binary_search_by_key(&start, |span|
  span.start)` across span counts $S \in \{0, 1, 2, 8, 32, 128\}$.
- **Term-control target offset translation table (`term_control.rs`):**
  translating each branch or fallthrough target offset into a reachable
  instruction ordinal scans `execution.instructions()` from the beginning; compare
  a transient `Vec<Option<u32>>` offset table against the linear scan across
  short and long plans.

## Interpreter loader path view, trace-literal unpacking, and term-control site search

Three `dreamvm-interp` leads involve representation or branching trade-offs to
measure on focused workloads:

- **Loader admission frozen `CodePath` view (`crates/dreamvm-interp/src/lib.rs`):**
  loader file admission clones `CodePath` and then clones its `dirs` slice into
  an `Arc<[PathBuf]>`. Sharing the `Arc<CodePath>` via an `AsRef<[PathBuf]>`
  view avoids the second vector allocation at the cost of one indirect slice
  projection.
- **Trace-literal binary chunk byte-aligned unpacking (`selected_call_trace_literal.rs`):**
  unpacking complete bytes via `bits.to_be_bytes()[..width / 8]` when the
  destination is byte-aligned avoids bit-by-bit loop work on 8–64 bit chunks;
  measure against short and unaligned bitstring controls.
- **Native term-control site directory binary search (`selected_native_term_control.rs`):**
  site lookup (`source_ordinal`, `advance_original_direct_sources`, and
  `selection_successors`) linearly scans sites that are already sorted by
  strictly increasing source offset; compare `binary_search_by_key` against the
  linear scan on short (1–4 site) and large plans.

## Code server primary archive entry index and Rustler dirty-handle locking

Two leads in `dreamvm-code-server` and `dreamvm-rustler-shim` trade a cached index
or atomic fast path against baseline container costs:

- **Primary archive entry index (`crates/dreamvm-code-server/src/code_path.rs`):**
  `CachedPrimaryArchive` clones `PrimaryArchiveBytes` (`Arc<[u8]>`) and walks zip
  central-directory headers on each `contains_dir` or `list_dir_entries` query.
  Building an immutable directory-and-entry index inside `OnceLock` alongside the
  parsed archive would avoid repeated central-directory walks on archive-backed
  releases at the cost of one upfront index build per primary archive.
- **Rustler `DirtyHandle` atomic state check (`crates/dreamvm-rustler-shim/src/env.rs`):**
  `DirtyHandle` guards `done` and `waker` under a `Mutex` on every dirty NIF poll
  and completion wake. Packing the terminal state bit into an `AtomicU8` beside an
  `AtomicWaker` (or checking an atomic completion flag before locking) could
  reduce lock traffic under contended dirty NIF wakeups; measure on a dirty-NIF
  benchmark before replacing the single mutex.

## Jiffy map encoding snapshot projection and duplicate-key lookup

Two `dreamvm-bif-jiffy` leads trade snapshot-boundary or hash-lookup work against
allocations:

- **Direct map snapshot projection (`crates/dreamvm-bif-jiffy/src/selected.rs`):**
  encoding a map drains its snapshot into a destination-owned list of `{Key,
  Value}` tuples via `advance_map_snapshot` before `ObjectTail` projects the keys
  and values back out. A purpose-bound snapshot advance method on
  `YieldingResumeContext` that yields retained key and value root IDs directly in
  exact-key order would eliminate the temporary tuple and cons cells.
- **Borrowed duplicate-key lookup under `dedupe_keys` (`selected.rs`, `parser.rs`):**
  when `dedupe_keys` is enabled during decode, candidate object members clone key
  bytes before inserting into the `seen` set; querying `HashSet::contains` with a
  borrowed slice before cloning avoids allocations on duplicate keys at the cost of
  a second lookup on unique keys.

## Persistent-term lock scope, fused point updates, and HAMT cursor retention

Three `dreamvm-persistent-term` leads in `crates/dreamvm-persistent-term/src/store.rs`
and `crates/dreamvm-term/src/execution_word/persistent_term_store.rs` warrant
measurement across single- and multi-threaded workloads:

- **Unused-candidate retirement outside write guard:** when `put_new` or
  `put_if_changed` is a no-op, returning the unused source roles from the mutation
  outcome and retiring them after releasing the exclusive write guard matches
  `retire_publication`'s displaced-version drop discipline.
- **Point-lookup read-lock hold vs version clone (`get/1`, `get/2`):** compare
  holding the table read lock across lookup against cloning the version `Arc` under
  the lock and hashing/traversing outside across immediate and compound keys.
- **Fused absent/changed key hash and retained snapshot HAMT cursor:** fusing the
  existing-value check and insertion preparation into one point-update operation
  avoids hashing the key twice on absent `put_new` or changed `put_if_changed`, and
  retaining the allocation-free owning HAMT cursor inside `get/0` and `info/0`
  snapshot state avoids reconstructing the root-to-leaf path on every row.

## Classic and modern socket registry, batching, framing, and buffer leads

Ten `dreamvm-bif-inet` leads trade secondary indexes, buffer pooling, or specialized
syscall paths against baseline complexity:

- **`PrimSocketRegistry::close_owned_by` owner index (`socket_nif.rs`):**
  maintaining a per-owner descriptor set alongside the socket registry would bound
  process-exit socket cleanup to $O(K)$ owned sockets instead of scanning all open
  descriptors.
- **`MmsgContinuation` payload buffer reuse (`socket_nif.rs`) and flat `sendmmsg`
  iovec arena (`socket_sendmmsg_selected.rs`):** reusing payload buffers across
  multi-message continuation yields and flattening per-message `Vec<iovec>` slices
  into one contiguous scratch vector reduce per-batch heap allocations on high-rate
  UDP workloads.
- **Binary-only modern socket receive syscall path (`socket_nif.rs`):** branching
  to `recv`/`read` when caller flags discard source address metadata avoids
  `sockaddr` buffer setup and address projection on connected stream sockets.
- **Interface ioctl geometric buffer growth (`socket_ioctl.rs`):** doubling the
  `SIOCGIFCONF` buffer from 32 entries instead of growing by 10 `ifreq` records per
  retry bounds syscall retries on hosts with many network interfaces.
- **Soft-only `inet:getopts/2` fast path (`inet_getopts.rs`):** skipping kernel
  descriptor inspection when an option request contains only VM-soft options avoids
  lock and syscall overhead in tight option-query loops.
- **Fragmented line and HTTP delimiter scan cursor (`tcp.rs`, `resource/reader.rs`):**
  recording the already-scanned prefix length across partial reads avoids
  rescanning earlier chunks when assembling long fragmented lines.
- **Lazy UDP landing buffer allocation (`udp.rs`), direct IPv4 multicast filter
  packing (`socket_nif/options.rs`), and direct bounded TCP stream receive buffers
  (`tcp.rs`):** deferring UDP landing buffers until first receive, streaming
  `IP_MSFILTER` source addresses directly into the syscall payload buffer, and
  reading bounded `< 64 KiB` passive TCP receives directly into destination binary
  storage reduce idle memory and intermediate copies.

## Direct MAC and streaming cipher binary data borrowing behind `borrow-direct-binary-data`

`dreamvm-bif-crypto` copies MAC message payloads and streaming cipher updates into owned buffers during BIF execution. The crate already contains a default-off feature `borrow-direct-binary-data` that explores borrowing contiguous aligned binaries directly across the lexical invocation via `with_binary_bytes`. However, borrowing binary arguments introduces a two-loan lifetime trade-off when multiple binary operands (such as key, IV, and data) are inspected simultaneously or when fallback unaligned projections occur. This change requires matched release A/A and seven pinned interleaved A/B benchmark measurements across aligned, unaligned, and sub-binary slices before promoting or removing the feature gate.

## ChaCha20-Poly1305 single-pass AEAD decryption

In `dreamvm-bif-crypto`, `crypto_one_time_aead_selected` for ChaCha20-Poly1305 currently performs a separate Poly1305 tag computation or verification pass before decrypting ciphertext into plaintext. Modern AEAD implementations often combine tag calculation and decryption in a single streaming pass. Adopting single-pass decryption requires handling truncated authentication tags (supported by OTP's crypto API) and maintaining exact failure semantics without leaking unauthenticated plaintext on MAC mismatch. Verify parity against OTP oracle test cases and measure throughput across 64 B to 64 KiB payload sweeps before adopting.

## Native parent-record scratch pool across cold invocations

`dreamvm-jit-cranelift::execution_word_invocation::Scratch::new` allocates two vectors (`parents` of capacity $2N$ words, zeroed, and `typed_parents` of capacity $N$) for every cold native entry. While scratch is preserved across reduction yields on the active continuation, non-yielding calls and bytecode exits drop the scratch upon return. A process that repeatedly invokes short native functions pays heap allocation and zero-fill overhead on each entry. Recycling `Scratch` through a thread-local pool or scheduler-owned free list would eliminate per-entry allocation, but introduces shared or thread-local state. Measure memory footprint and CPU instructions on tight native loop benchmarks before scheduling.

## Ordered map iteration linear association scan

The first `maps:next/1` on an ordered, reversed, or comparator-ordered iterator
(`crates/dreamvm-bif-maps/src/next.rs:551-605`) materializes the map's
associations and searches that same association list from its head for each
requested key. For a complete $N$-key traversal, every association rank is
searched once, giving exactly $N(N+1)/2$ exact equality requests and
association-cell visits, independent of the order of the unique requested keys.
Yielding bounds each slice but does not remove the quadratic total. At $N=10000$
this is 50,050,000 searches to emit 10,000 results.

Replace the repeated `Scan` stage with a bounded rooted point lookup using the
existing map owner's query service, exposed through the yielding destination
boundary (`YieldingResumeContext`). Keep the requested key in the result,
preserve arbitrary comparator ordering, duplicate requested keys and missing-key
`badarg`, and retain the map/key/value seats through `Pending` and construction
refusal. Do not introduce a second map implementation.

## Prepared relocatable module body retention

`prepare_relocatable_module` in `dreamvm-ir/src/relocatable.rs` decodes and
validates a symbolic module, retains its image and FunT scratch capacities,
then discards the body. `PreparedRelocatableModule::bind` reconstructs and
validates the body again, including ETF roots and derived tables.

Retain the validated portable module plus explicit canonical relocation sites;
resolve fresh direct BIFs, external static/process slots and optional
function-head intercepts at bind. Validation placeholders cannot execute. This
needs a coordinated prepared representation/API design across the loader and
JIT consumers and memory measurement on retained batches, literal/function/BIF-heavy
modules, small controls, changed registries, missing BIFs and ordinary raw
fallback.

## Erlang VM batching across oracle generators

Several oracle generators and verification commands in `crates/xtask/src/oracle/`
spawn separate Erlang VMs where a single batched run would suffice:

- **Interp oracle fixture batching (`interp.rs:226-245, 312-318`):** Each
  distinct fixture in the committed oracle costs one `mise exec -- erl -noshell`
  boot to evaluate that fixture's entries, where one program over all fixtures
  (same `-pz fixtures_dir`, same `-pa fmt_dir`) would boot once. Preserve
  per-fixture error attribution using a per-fixture delimiter line (the
  transcript pattern used by `lists.rs`, `maps.rs`, `process.rs`, `zlib.rs`,
  `zstd.rs`).
- **PG spot-check consolidation (`pg.rs:65-142, 166-169`):** `run_spot_check`
  is called ten times under `gen_pg_oracle`, each a separate `erl -noshell` boot.
  Assigning distinct scope names per check and tagging per-check output lines
  allows one joined eval program to perform all ten checks.
- **Loader oracle fixture batching (`loader.rs:152-161, 244-247`):**
  `project_fixture` spawns `erl -noshell` once per fixture, costing eight VM
  boots across `FIXTURES`. Batching into a single `erl` invocation iterating
  fixtures with the `IDX|` delimiter pattern avoids seven cold VM starts per sweep.

## Committed oracle file read deduplication

Partial-regenerator verify paths across thirteen oracle modules (`oracle/gc.rs:155-160, 192-193`,
`lists.rs`, `maps.rs`, `persistent_term.rs`, `process.rs`, `zlib.rs`, `zstd.rs`,
`interp.rs`, `bif.rs`, `code_server.rs`, `counters.rs`, `ets.rs`, `application.rs`)
call `build_*_oracle_toml()` (which reads the committed oracle from disk to parse
entries and carry provenance), and then read the identical file a second time to
byte-compare against regenerated output. Returning the committed text in the
build tuple or threading a pre-read buffer down eliminates the redundant file
read per verify per sweep.

## Native-text-corpus duplicate BEAM parsing

`dreamvm_loader::parse_beam(&input.bytes)` runs on every input in the pre-pass
(`validate_module_identity_merge`, `crates/xtask/src/native_text_corpus.rs:1199`)
and again per input in `observe_module` (line 1259). The pre-pass's drift and
ambiguity checks are largely recomputed later in `observe_module`. Eliminating
the duplicate parse trades early fail-fast ordering against memory/time, or
requires caching derived `(module_name, raw_sha256)` metadata from the first
parse without retaining the full container representation tree in memory.

## Code-service waiting queue rotation and single-module query narrowing

Three `dreamvm-sched` code-service leads in `crates/dreamvm-sched/src/code_service.rs`
trade queue rotation or targeted lookups against queue and metadata overhead:

- **Concurrent query queue partitioning (`code_service.rs:163`):**
  `claim_concurrent_queries` removes accepted entries from `self.waiting` by index
  (`remove(index)`), shifting trailing queue elements on every accepted query and
  causing $O(N^2)$ element moves when queries and loading mutations interleave.
  Partitioning the queue in a single bounded pass (popping up to the initial
  length, appending accepted queries to claimed, and pushing retained items back
  to `waiting`) bounds queue movement to at most one rotation per retained entry.
  Compare all-miss, all-query, and interleaved mutation workloads to verify that
  rotation overhead does not exceed shifting on short queues.
- **Observed code cancellation queue rotation (`code_service.rs:252`):**
  when test observability is enabled, `cancel_caller` allocates a second
  `VecDeque` with `self.waiting.len()` capacity, drains `waiting` to record
  cancelled terminals, and replaces the queue with retained survivors. Rotating
  `self.waiting` in place with `pop_front` and pushing survivors onto the back
  preserves already allocated capacity and avoids allocating a second queue
  during cancellation bursts. Verify spare capacity retention against peak memory
  on bursty code query cancellation.
- **Single-module status query narrowing (`code_service.rs:1300, 1459-1470`):**
  `code:module_status(Module)` currently builds a full status snapshot `HashMap`
  covering every loaded and preloaded module, cloning names and `LoadedFilename`
  metadata across the entire VM before extracting the single requested entry.
  Narrowing `ModuleStatusRequest::One` to query `CodeServer::entry` directly and
  checking preloaded fallback only when absent avoids full-registry enumeration
  and filename clones for point queries. Verify loaded-before-preloaded precedence
  and exact reduction charging across current, old, preloaded, and absent modules.

## Scheduler arena scanning, virtual clock work, and system-event FIFO leads

Four `dreamvm-sched` scheduler leads in `crates/dreamvm-sched/src/beam.rs` trade
arena traversal, clock census, or FIFO storage against inspection cost:

- **Bounded system-event FIFO ring buffer (`beam.rs:885-890, 1132-1134`):**
  the scheduler's bounded system-event FIFO stores up to 12 events in a boxed
  fixed-capacity array and shifts all remaining entries left on every `pop`. A
  burst of $M$ events performs $M(M-1)/2$ element moves. Replacing the shifting
  array with a `VecDeque` or head/tail ring-buffer index eliminates element
  shifting on pops. Verify scheduler field size and cache footprint on
  uncontended single-event paths before changing representation.
- **Trap existence short-circuit predicate (`beam.rs:4646`):**
  `has_pending_traps` accumulates `parked |= ...` via `visit_residents`, walking
  every allocated arena slot up to the high-water mark even when the very first
  resident has an outstanding trap. Providing a short-circuiting predicate (`any`)
  over resident bodies allows early termination on the first matching trap,
  reducing idle trap-wait drive overhead on large resident arenas. Compare dense,
  sparse, and no-trap arenas to ensure no early termination on non-trap or
  pollable states.
- **Virtual timer query real-clock census skipping (`beam.rs:4692`):**
  `time_until_next_timer` eagerly calls `has_beam_tasks` and conditionally locks
  `clock_monitors` to compute real-clock correction work, only to discard the
  result when `virtual_clock.is_enabled` is true. Deferring the real-clock work
  census inside the `!virtual_clock.is_enabled` branch eliminates the arena scan
  and monitor lock acquisition whenever virtual time is active. Verify timer
  calculation and clock-correction behavior across virtual time freeze/unfreeze
  transitions.
- **Process snapshot rendering keyed owner lookup (`beam.rs:4389, 4462-4470`):**
  `render_process_snapshot` collects vectors of all native-host and fiber PIDs and
  performs linear `Vec::contains` scans for each of $N$ resident rows ($N \times (H
  + F)$ comparisons). Replacing linear scans with direct lookups against the
  existing `HostAttachmentStore` resident map and fiber PID map preserves
  native-before-fiber precedence while eliminating intermediate PID snapshot
  vectors. Measure rendering latency on large resident populations with mixed
  native, fiber, and BEAM processes.

## Process kernel statistics staging, binding broadcast channels, and setter lock scope

Four `dreamvm-sched` kernel leads in `crates/dreamvm-sched/src/process_kernel.rs`
optimize introspection, affinity fanout, and configuration transactions:

- **Queue statistics direct reduction and list consing (`process_kernel.rs:46216, 46326-46353`):**
  `RunQueue` and `TotalRunQueueLengths` scalar queries capture a run-queue snapshot,
  allocate and fill an intermediate `Vec<u64>`, and then sum the vector. Similarly,
  list queries stage values into a `Vec<BuiltTerm>` before converting them to a cons
  list. Folding the scalar sum directly from the snapshot and dirty counts, and
  building cons cells directly while traversing the lengths in reverse, avoids
  intermediate vector allocations for scalar and list statistics. Verify
  saturating arithmetic and exact reduction charges before removing intermediate
  staging.
- **Fire-and-forget scheduler binding broadcast channels (`process_kernel.rs:46673`):**
  broadcasting a scheduler binding change allocates a Tokio oneshot channel for
  each scheduler, but the broadcaster discards every receiver without waiting for
  replies. Making the reply channel optional (`Option<QueryReply>`) on
  `SchedulerBindChange` allows fire-and-forget broadcasts to send `None`,
  eliminating $O(S)$ channel allocations per binding policy change while
  preserving reply channels for callers that require explicit acknowledgement.
  Verify affinity enforcement and error reporting across multi-scheduler
  topologies.
- **Scalar system flag preliminary setter lock scope (`process_kernel.rs:46901, 47231-47254`):**
  setting any system flag acquires the selected setter lock for a preliminary
  invalid-variant check, but the check returns `false` for all variants except
  `MaxHeapSize`, `DirtyCpuSchedulersOnline`, `SchedulersOnline`, and
  `SequentialTracer(Some)`. Unrelated flags immediately drop the lock and reacquire
  it in the subsequent revision loop. Narrowing the preliminary lock and
  validation exclusively to the four variants that use it avoids an unnecessary
  lock/unlock cycle for common scalar system flags.
- **Unordered node-monitor removal with `swap_remove` (`process_kernel.rs:55592, 66908`):**
  disabling a `monitor_node` subscription and committing nodedown cleanup locate
  the target node in `node_monitors` and call `Vec::remove`, shifting all trailing
  subscription rows. Because node-down notification filters subscriptions by
  matching node name and emits identical owner PID events regardless of relative
  position, substituting `swap_remove` avoids shifting suffixes during monitor
  cleanup. Verify duplicate subscription multiplicity and event delivery order
  across multi-node topologies before adopting.

## Port scheduling receive trace snapshot and crashdump status label lifetime

Two `dreamvm-sched` trace and diagnostics leads reduce snapshot allocation and
string copying:

- **Message-free Port scheduling RECEIVE trace snapshot elimination (`process_kernel.rs:84733, 84286-84292, 84863-84868`):**
  `prepare_port_command_input` unconditionally snapshots RECEIVE trace routes even
  when the command has no RECEIVE message. Read readiness immediately retires the
  unused snapshot, and non-bang connects skip the receive phase entirely when
  `message.is_none()`. Allowing the private event route builder to accept an
  optional event class and skipping the RECEIVE route snapshot when `message` is
  `None` eliminates route vector allocations, pin reservations, and owner
  retention on message-free driver commands. Verify trace event delivery and
  timestamp ordering across active port trace sessions.
- **Crashdump process status label lifetime (`process_kernel.rs:6437, 96662`, `dreamvm-process/src/table.rs:287`):**
  `ProcessSnapshot` constructors map process lifecycle states to fixed static
  strings and allocate owned `String`s for each row, which
  `logging::crashdump::ProcessInfo` then receives and retains. Carrying
  `Cow<'static, str>` through `ProcessSnapshot` and crashdump DTOs allows static
  lifecycle labels to remain borrowed while retaining owned string support for
  dynamic or deserialized status text. Measure memory allocations during whole-VM
  crashdump generation on systems with high process counts.

## Earlier rejections to re-verify

These changes were rejected before 2026-10-13, mostly for missing a fixed
improvement threshold that no longer applies. Their numbers below are the
original measurements, not re-verified against current code. Re-measure each
against the current code before deciding it; record the result in
[`rejected/`](rejected/README.md) only after that.

### Complete borrowed native loop regions

Generated native code ran a whole admitted counter loop (checked small-integer
arithmetic, frame transitions, and the same-function backedge) inside one
borrowed Dispatcher invocation, crossing back to the Dispatcher only for each
effect-capable `CallExt` and for exceptions or exit, behind the default-off
`dreamvm-jit-cranelift/borrowed-loop-jit` feature. Unverified 2026-10-12
measurement: the `perf-subsystems.sh` `counters_add` row (four workers,
3,000,000 additions each), three interleaved pairs against the default
release, cut median whole-command CPU from 17,494 ms to 14,898 ms (-14.84%)
at one scheduler on the selected CPU and by 23.28% at four schedulers on the selected core set. The
append and regression-control rows were not run. It was rejected for missing
20% at one scheduler, and its source was deleted.

### Direct tail staging for message graph copy

When copying a message's term graph, the candidate fed the lexical graph
trace straight into the canonical destination tail writer, removing the
intermediate `PreparedTermBuild` node, value, and placement plan for tuple,
cons, pid, and reference graphs (`dreamvm-term`
`region_set/storage/direct_copy.rs`). Unverified 2026-10-11 measurement: three
interleaved release pairs on the selected CPU: `ring:run(1000, 750000)` total CPU -2.69%,
instructions -2.06%, cycles -2.78%; `ping_pong_bench:run(300000)` total CPU
+0.22%, instructions +0.49%, cycles +0.51%. It was rejected for missing a 5%
ring improvement, and its source was deleted.

### Exact 32-bit big-endian bit-match command

The shared bit-match command engine recognized the command pair
`EnsureAtLeast(size 32, unit 8)` followed by an unsigned big-endian 32-bit
`Integer` on a byte-aligned cursor, and read one `u32` directly; anything else
took the generic engine. It added no native ABI, so the interpreter, AOT, and
JIT all used it. Unverified 2026-08-02 measurement on the
`jit_bitmatch:sum32/2` fixture (a 1 MiB binary walked 64 times, 16,777,216
fields), nine alternating rounds with a zero-iteration run subtracted:
interpreter instructions -0.05%, JIT instructions -0.15%, JIT cycles -12.79%.
It was rejected because instructions barely moved.

### Packed-atomic wake word for arrival ingress

The candidate kept the arrival-ingress lifecycle but packed the wake tag and
generation into one atomic word instead of keeping wake state under the
ingress mutex. Unverified 2026-08-11 measurement on isolated stage-and-drain
loops: instructions +2% to +3% on every remote and burst row, loop time from
-1.76% to +1.12%, and no requested-byte or memory gain. It adds a second
synchronization path beside the mutex. Re-measure only if ingress wake
handling shows up in a messaging profile.

### Allocation index layouts in dreamvm-alloc

Three address-index layouts were measured on 2026-10-09 as the CPU overhead
of the installed observer against an uninstalled build on the ring workload,
each in its own run, so the comparisons between them are directional only.
The index layout in place then cost 13.22% CPU and 11.71% instructions.

- Grouped account retention: one account handle per active origin and shard,
  with entries holding an equality key and size instead of their own handle.
  12.27% CPU, 12.92% instructions.
- Dense reusable accounting slots: per-shard vector slots in place of a second
  map from origins to accounts. 11.06% CPU, 11.87% instructions. The current
  index has no such second map; confirm whether the idea still applies.
- Flat address table: a `System`-allocated flat table in place of the hashbrown
  map, entries keeping their account handles. 13.39% CPU, 10.70% instructions.

The index has since gained per-thread counter stripes and backend resizes, so
re-measure against the current code with the crate's fixed-work bench and an
integrated workload before deciding.

## Wake-driven process trace_info wait

`trace.rs::SelectedTraceInfoSeed::resume` polls the target process's introspection
reply future with `std::task::Waker::noop()` and yields reductions whenever the
answer is pending (`YieldingBifStep::Yielded { reductions: 1 }`). Because `Yielded`
keeps the querying process runnable on the scheduler queue, a pending process trace-info
query repeatedly consumes scheduler slots and re-acquires reply-cell mutex locks until the
target process handles the request.

In contrast, `erlang:process_info/2` in `process.rs` awaits the same underlying introspection
reply future asynchronously via `NativeOutcome::TrapFuture`, parking the querying process until
woken by the target's completion signal. Moving `trace_info` to a wake-driven trap requires
cross-crate resume recipe support (or scheduler yielding continuation waker integration) capable
of handling fallible introspection terminal publishing (`ResidentTraceInfoFailure::Badarg` and
`ResidentTraceInfoFailure::SystemLimit`), which current `ResumeRecipe` primitives in
`dreamvm-error` do not express.

## First-use JIT compile time

Code that runs once pays for Cranelift compiling it. Compiling a source escript
of about 300 lines (the `dream_socket_operation_queue_diff` driver with its
`main` body removed, so about 20 functions are unused) on a release `dreamvm`
spends about two thirds of its samples in Cranelift codegen, mostly regalloc2
and ISLE lowering. DREAM's own lowering is under 1% and the interpreter about
6%. Most of the cold-versus-warm compile difference is that first use: DREAM
compiles each of OTP's compiler modules to native code when it is first called.
Cranelift accounts for about 80% of the cold gap to OTP; the rest is slower
steady-state compile work and VM boot.

| Run (release, loaded host) | DREAM | OTP 29.0.5 |
|---|---|---|
| `escript` cold, whole run | 3.5–3.7 s | 0.5–0.6 s |
| `compile:forms/2` cold | 2.2–2.5 s | 0.035 s |
| `compile:forms/2` warm (second call, same VM) | 0.46–0.87 s | 0.035 s |
| `escript` cold, `regalloc_algorithm = "single_pass"` | 1.9–2.0 s | |

The single-pass row adds `flag_builder.set("regalloc_algorithm",
"single_pass")` next to `opt_level` in `dreamvm-core-jit/src/compiler.rs` and
changes nothing else; it was not kept. Single-pass allocation trades generated
code quality for compile speed, so the lead is a JIT policy decision for the
performance phase. It needs the steady-state benchmark suite and the pre-C1/C3
reference beside the cold-start number, not this number alone. Tiering (run
cold code in the interpreter and compile only hot functions) is the other
candidate.

Replay: `dreamvm escript <file>` against `escript <file>` with
`DREAM_OTP_ROOT` set to the pinned OTP, and per-pass times from
`compile:forms(Forms, [time, binary, return_errors])` on the same source as a
module. The figures above come from a host with load average 50–110, so
repeat them on a quiet host before deciding.

## Work owned elsewhere

- Boxed-term allocation and build arenas are owned by
  [term-build-arena.md](../design/term/term-build-arena.md) and the project backlog.
- Shared byte-aligned sub-binaries are owned by
  [arc-b-refc-binaries.md](experiments/arc-b-refc-binaries.md) and the backlog.
- Native coverage and message-operation work follow the
  [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md) and
  [statepoint contract](../design/native/native-statepoint-kernel.md).
- Atom-table shard locks and the cross-scheduler inbox need a new contention
  profile before reopening. Existing profiles did not find them significant.
- Distribution send copying is an erly-owned seam already recorded in the
  backlog.

## Leads retired by current code or measurement

Do not reopen these from an old run note alone:

- ETF encode and decode now walk DREAM terms directly. The old intermediate
  `erly_etf::Term` codec lead is obsolete.
- The large `MakeFun3` instruction payload is boxed and an instruction-width
  test guards the result.
- Dense integer `select_val`, keyed ETS selection, match-spec caching, local PID
  keys, signal scans, process BIF context setup, and external-call lookup have
  all received their targeted changes.
- Per-instruction cost sidecars and hot/cold instruction splitting regressed or
  failed to justify their added complexity in measurement.
- A manually maintained per-process "has resources" flag was rejected because
  a missed update can leak resources. Revisit resource-drop cost only with a
  safe discriminator and a fresh profile.

New evidence can reopen a lead. A dated claim that its old implementation still
exists cannot.
