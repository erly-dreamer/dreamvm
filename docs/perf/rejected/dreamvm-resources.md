# dreamvm-resources rejected performance changes

## Deferring every prim_buffer binary freeze until append preparation

- **Idea:** In the real `prim_buffer:write/2` producer, retain each collected
  binary as `OwnedBufferAppendChunk::Bytes(Vec<u8>)` instead of immediately
  converting it to `Arc<[u8]>`. At the original resource append preparation,
  copy small cohorts into the accumulator and freeze only direct cohorts.
  Retain already-frozen chunks across result-admission refusal. Keep original
  generation/length checks, bounded work, 64-element partial commits and the
  actual registered provider, resource and interpreter roots.
- **Verdict:** `not worth its complexity` in this fully deferred shape. It
  saves actual allocations and improves the many-small-input control, but
  retains spare Vec capacity for an entire large cohort, increasing its
  measured producer-origin peak by about 47.4%. Reject this unbounded-by-input-
  length deferral, not the genuine redundant-freeze finding or every narrower
  ownership design. The candidate remains unselected; its complete source is
  preserved in experiment history and frozen source/binary bindings.
- **Evidence:** 2026-10-15, Linux x86-64, Intel Core Ultra 9 285HX, System
  allocator. Matched ordinary release BIF, resource and scheduler libraries
  used opt3/debug0/test=false without observers. The sole candidate feature
  difference was direct `prim-buffer-owned-chunks` on BIF and resources; the
  same benchmark-only scheduler helper returned same-VM owned inputs for both.
  The maintained `prim_buffer_write` benchmark executes the actual registered
  provider via committed `fun_call_test:apply_sequence/3`, validates exact
  results, FIFO bytes, generation and cleanup, and retains original resources
  and input roots. One/four independent VMs and the separately identified
  one-VM/four-home shared-buffer controls must not be conflated.

Sixteen fixed-work rows each ran a warm pair, seven A/A pairs and seven
interleaved A/B pairs, pinned to CPU2 or CPUs2/3/4/5 after a serialized quiet
host gate. All480 records validated; all1440 active instructions/cycles/task-
clock PMU observations ran100%, excluding960 inactive hybrid rows. Instructions
and cycles include the Python wait4 wrapper plus child and workers; CPU is the
child's user+system time, and RSS is its peak. Whole-command setup, publication,
validation and destruction remain included. These are component measurements,
not application throughput or isolated copy latency.

| Case / owners | Instructions delta | Cycles delta | CPU delta | A/A CPU delta | RSS delta |
| --- | ---: | ---: | ---: | ---: | ---: |
| small8 /1 | -0.195% | -0.105% | -0.399% | +0.543% | +0.295% |
| small8 /4 | -0.113% | -0.982% | -0.834% | +0.106% | +0.732% |
| flush700 /1 | -0.197% | +0.182% | -0.322% | -0.642% | -0.257% |
| flush700 /4 | -0.207% | +0.814% | +0.929% | -0.267% | +1.316% |
| below1023 /1 | -0.641% | -0.415% | -0.168% | -0.685% | -0.197% |
| below1023 /4 | -0.529% | -0.047% | -0.148% | +0.758% | +0.617% |
| seeded1024 /1 | -0.199% | +0.260% | +0.449% | -0.143% | -0.255% |
| seeded1024 /4 | -0.204% | +0.248% | +0.648% | -0.435% | +0.765% |
| direct2048 /1 | -0.035% | +0.543% | +0.357% | -0.491% | +1.115% |
| direct2048 /4 | +0.082% | -0.502% | -0.385% | -0.082% | +0.615% |
| large65536 /1 | +0.004% | -0.066% | -0.271% | -0.280% | +0.219% |
| large65536 /4 | +0.007% | +0.072% | +0.063% | -0.087% | +0.517% |
| partial65x8 /1 | -2.595% | -3.631% | -4.006% | +0.353% | +0.020% |
| partial65x8 /4 | -2.505% | -3.228% | -2.573% | -1.781% | +1.124% |
| shared direct2048 /4 | +0.015% | +0.320% | +0.160% | -0.032% | +0.508% |
| shared large65536 /4 | +0.012% | -0.863% | +0.068% | +0.305% | +0.265% |

Original processes perform32 writes. Small, flush, below, seeded, direct and
large inputs contain one binary of the named length; partial contains65
8-byte binaries. Aggregate batches are1024 for small,512 for flush/below/direct,
256 for seeded/partial and16 for large, evenly divided among workers. The
seeded case adds actual4096-byte then1024-byte setup writes, included in CPU
but excluded from target receipts. Shared rows retain32MiB output until all
four homes finish:512 direct batches or16 large batches. Shared output is
verified once globally, with no midwrite discard. The single-owner partial
CPU medians are218.947→210.175ms, disjoint ranges and all seven pairs improve;
four-owner partial has overlapping ranges and two adverse pairs. All sixteen
RSS ranges overlap. Small positive seeded/flush medians are retained as costs
or uncertainty, not claimed parity. Neither direct nor shared timing shows a
qualified direct-freeze benefit.

Separate heaptrack diagnostics used the exact frozen ordinary ELFs, serially,
with16 and32 aggregate batches for small8, direct2048 and partial65x8, both
peers: twelve profiles with exact receipts. Producer-origin traces contain the
actual `PrimBufferWriteContinuation::resume`; cumulative requested-byte slopes
include its nested admission/flush allocations, not only raw input storage.

| Case | Baseline calls/write | Candidate calls/write | Baseline requested B/write | Candidate requested B/write |
| --- | ---: | ---: | ---: | ---: |
| small8 | 7 | 6 | 728 | 736 |
| direct2048 | 7 | 7 | 4808 | 4840 |
| partial65x8 | 139.3125 | 74.3125 | 5188.5 | 4620.5 |

Fractional common costs reflect actual flush amortization across32 writes.
The actual64-seat chunk slab grows1024→1536B: baseline allocation requests
64/128/256/512/1024B, candidate96/192/384/768/1536B. Thus removing one temporary
Arc per small input does not prove lower cumulative requested bytes. Producer-
origin simultaneous peaks for small/direct/partial are976→992B,
69440→69472B and21272→20752B. These origins include backings subsequently held
by the resource; whole-process setup peaks around3.13–3.20MB dominate and vary.
No process-memory saving is claimed.

A separately rebuilt matched supplement adds64 binaries of65536 bytes with
one actual write per process, using the same fixture/provider and ownership.
All eighteen reduced shapes pass each peer at that source. Four additional
heaptrack profiles use one and two real cohort writes on one owner. For one
write, producer-origin live peak is4321800→6371656B (+47.431%); intercepted
whole-process heap peak is11665265→13715122B (+17.572%). Two writes reproduce
+47.378% producer and+17.570% whole-process peaks. Allocation counts are
unchanged (268/535 producer-origin calls); requested bytes increase992B per
write from slab growth. Source-buffer allocation requests reach130096B, with
varying capacities because source windows share the32k work budget. Original
collection freezes and releases spare capacity per binary; full deferral holds
all64 Vec allocations until preparation. These are actual requested-heap peaks,
not allocator-resident/RSS estimates. No extra cohort timing was run: the
original sixteen numerical rows retain their original source scope.

- **Source:**

  ```text
  original collection: collect bytes -> Arc::from(Vec) per binary
  rejected collection: collect bytes -> Bytes(Vec), retain up to64 inputs
  rejected preparation under original resource mutex:
      validate length/generation; reserve same queue/accumulator geometry
      if direct: freeze each Bytes(Vec) -> Shared(Arc), retaining on refusal
      else: copy bytes directly into accumulator after terminal admission
  ```

  Frozen bindings, original sixteen AA/AB packets, twelve initial profiles and
  four supplementary profiles preserve exact source, tools, ELF hashes and
  original outputs. Retry pointer-identity and actual scheduler RootInventory
  refusal/resume laws are separate functional evidence, not profiler outcomes.
- **Reopen when:** A narrower producer freezes inputs whose own length already
  guarantees direct append before retaining the cohort, and a new matched
  comparison preserves the small-input benefit without the measured large-
  cohort retention cost. Keep the exact runtime/refusal/partial-commit laws,
  populated/shared controls and explicit layout/requested-byte costs. No
  universal impossibility or deferred/backlog disposition follows from this
  candidate rejection.

## Batching every resource-monitor cohort above one token

- **Idea:** Use the already sorted owning monitor vector to filter each
  opposite allocation/target bucket once, rather than repeatedly retaining it
  for every token. Start batching at two tokens; retain the original singleton
  helper and a singleton opposite-bucket fast path. Add no layout or scratch
  allocation, and preserve primary removal and callback registration order.
- **Verdict:** slower on small populated cohorts. Reject the above-one cutoff;
  the selected implementation retains original cleanup through sixteen tokens.
  This does not reject cohort filtering for larger inputs or establish a
  universal crossover at sixteen.
- **Evidence:** 2026-10-15, Intel Core Ultra 9 285HX/Linux, default-feature
  owning-crate release executables, System allocator, CPU 2 or CPUs 2–5.
  Every one of 38 rows has seven alternating pinned A/A pairs followed by
  seven alternating A/B pairs against the original per-token cleanup, with
  builds and timing serialized. The maintained actual NativeResourceArc
  lifecycle admits 65536 primary monitors total, creates/finally releases
  real resources, exits real domain liveness records or demonitors, and drains
  real callbacks. Mixed cases interleave 64 unrelated survivor monitors;
  one/four owners share one resource domain. Exact indexes, reservations,
  callback tokens and single-owner FIFO are checked. Full fixture bookkeeping
  is included, so these are neither isolated mutex-hold nor application gains.

  Mixed N16 exit instructions are -0.817%/-0.822%, cycles +2.677%/+0.841%,
  child user+system CPU +3.157%/+0.406%, A/A CPU -0.194%/+1.040%.
  Mixed N16 final release instructions are -1.120%/-0.154%, cycles
  +1.752%/+14.203%, CPU +2.807%/+10.467%, A/A -0.014%/-1.227%.
  Four-owner fan-in exit N256 costs +5.672% CPU/+1.948% cycles
  (A/A CPU -2.859%); one-owner fan-out final release N4096 costs
  +0.853% CPU/+1.131% cycles (A/A -0.484%). Unchanged four-owner
  demonitor N16 is +1.839% CPU/+3.983% cycles with A/A +4.162%:
  retain this coupled threaded control rather than claiming parity.
  Dense N4096 exit improves CPU 48.436%/12.237%, and final release
  60.547%/23.749%; large-input gains do not erase the small-input costs.
  Monitor entries remain 64 bytes, with the same index vectors and no added
  allocation. The later cutoff16 and production campaigns compare separately
  against the original baseline; their ratios are not a direct cutoff1-versus-
  cutoff16 comparison. All raw results remain in the
  [monitor-cohort packet](../runs/resources-monitor-cohort-2026-10-15.json).
- **Source:** In both bulk methods, borrow the immutable withdrawn vector
  in registration order. After each original primary-map removal, use the
  original opposite-index single-token helper if cohort.len() <= 1; otherwise
  call one generic index helper. For an opposite bucket of length <= 1,
  retain(candidate != member). Otherwise binary-search for the member serial;
  only if still present, retain tokens whose serial is absent from the sorted
  owning cohort. Remove empty keys. Keep original reservation/job/notification
  actions in their original order. The selected source changes only the bulk
  cutoff to <= 16. Temporary methods and compile-time selector are deleted;
  source history retains the tested variant without extra tags or branches.
- **Reopen when:** A direct comparison against selected cleanup shows that
  batching smaller cohorts pays for its searches on populated and threaded
  controls, including the actual lifecycle and exact callback contracts.

## Conditional stores for the port profile queued-edge hint

- **Idea:** Keep a derived AtomicBool under the existing journal mutex, but
  store true only when capture grows events to length one, and false only
  when pop/close empties it (including an already empty explicit pop). This
  adds conditions to avoid stores while the queue remains populated.
- **Verdict:** no qualified advantage over the simpler unconditional-store
  hint, which is now selected. Delete the extra queue-boundary branches.
  The earlier provisional rejection of both hints relied on busy polling;
  that control changes retry frequency with a faster empty probe and cannot
  isolate producer publication cost. It did not establish scheduler regression.
- **Evidence:** Default-feature release, Intel hybrid Linux, 2026-10-15,
  seven pinned interleaved A/A then seven A/B pairs, no concurrent Rust builds.
  Actual reserve_reader capacity waits and enabled Notify owners perform
  one million total capture/drain operations on one/four independent journals.
  Boundary candidate instructions +31.473%/+47.195%, user cycles
  +6.612%/+22.479%, actual child user+system CPU -2.107%/+3.754%,
  A/A CPU -0.038%/-3.061%, against the mutex-only journal.
  The simpler hint's extended instructions are +33.043%/+29.876%, cycles
  +7.710%/+14.327%, CPU -0.129%/+4.794%, A/A +6.597%/-0.720%.
  Coupled wake traffic has overlapping ranges and changed await attempts;
  it establishes neither isolated store cost nor equivalent active traffic.
  Simpler final production empty CPU is -90.863%/-90.446%, populated
  -0.029%/-0.149%, synchronous traffic -3.295%/-3.718%. The unconditional
  empty-path gain justifies its accepted optional-active-profile trade and
  journal payload growth 144 to 152 bytes; State remains 48 bytes.
- **Source:** Conditional capture: after push, if events.len() == 1,
  pending_edges.store(true, Release). Pop and each close removal:
  if events.is_empty(), pending_edges.store(false, Release), before cancel
  callback. front probes Acquire false before the authoritative mutex.
  Reservations do not set the hint. All mutations remain under that mutex.
  Current code removes the conditions and stores the exact post-mutation
  nonempty state; no selector or alternative remains. Exact source/tree,
  all proper-wait rows and original stress snapshots remain in ancestry and
  [new evidence](../runs/resources-port-profile-qualification-2026-10-15.json)
  and [original stress data](../runs/resources-port-profile-hints-2026-10-14.json).
- **Reopen when:** A direct comparison against the selected simple hint shows
  a repeatable advantage under actual notification and capacity waits, with
  populated and empty checks, callback unwind and source order preserved.

## Retaining an oldest-first channel prefix

- **Idea:** Replace `Receiver::take_front`'s repeated whole-queue
  drain/reversal/restoration with a private retained `OwnedBatchDrain` ahead of
  the existing producer queue, both behind the same channel mutex. Refused
  heads stay ahead of retained and newer work. Complete drains join two owning
  iterators through a hidden `ChannelDrain`. Test always-present, optional
  moved/in-place, local-refill and helper-hinted forms; recycle depleted
  ordinary backing without moving live payloads.
- **Verdict:** slower on common singleton actual scheduler-signal work. Delete
  the tested prefix-retention variants, helper hint and private harness; restore
  the original queue/drain API. Retain the independently reproduced count-race
  fix. The quadratic source finding is genuine; this is a measured candidate
  rejection, not a false-positive claim or backlog deferral.
- **Evidence:** 2026-10-15, Intel Core Ultra 9 285HX/Linux. Default-feature owning
  crate release peers compare against the original queue with its pending-count
  race corrected. All 166 rows have seven pinned alternating A/A pairs, then
  seven pinned alternating A/B pairs, no concurrent Rust compilation. One/four
  independent owners use CPU 2 or 2..5; producer/consumer controls use 2/3 or0..7
  on one cpu_core PMU. Instructions/cycles are user counters; child CPU is
  wait4 user+system, excluding the common Python wrapper which is included in
  hardware/raw perf counters. Ordinary/prepared/refusal/full-drain controls
  verify fixed publications, exact FIFO and identity; notification controls
  enable before checking and await on empty. Busy-spin worker rows are stress
  only and cannot isolate producer cost.

  The decisive actual 184-byte `CrossSchedSignal::Unlink` singleton row runs
  524288 operations total, divided among one/four owners. The final hinted
  candidate uses+14.611%/+14.689% CPU (A/A +0.002%/+0.013%),
  +12.485%/+12.813% cycles and+10.625%/+10.614% instructions.
  Actual singleton full drains use+17.587%/+17.460% CPU
  (A/A -0.129%/+0.065%). Actual depth 16 ordinary CPU falls45.506%/45.135%;
  depth 4096 ordinary falls99.383%/99.146%, prepared 99.230%/98.785%.
  The latter rows use eight/four total bursts respectively, divided among
  owners, with complete seven-pair phases. They do not establish a net
  application gain or justify the common-path regression.

  Earlier scalar-only depth-one results were insufficient: optional-move was
  diagnostic without independently measured actual carriers. The unhinted
  local-refill actual singleton CPU regresses 26.012%/25.549%. Disassembly shows
  an extra private head helper boundary with large carrier copies. The inline
  hint removes that symbol, but the final common-path regression remains.
  Refusal rows additionally use existing-count saturation under the mutex,
  avoiding scans of newer prepared segments; ordinary rows isolate the hint.

  Scalar channel/drain shallow storage rises 88/104 to 192/208 bytes; actual
  signal channel/drain 256/272 to 528/544. Separate in-place prototype heaptrack
  diagnostics preserve allocation-call counts642/652/642/2689 for ordinary
  singleton 1000, ordinary4096x16, refused singleton 1000 and prepared 256x4.
  These are sequential diagnostic observations, not concurrent memory bounds
  or timing. Candidate42-test custody/FIFO/closure checks and fresh-eyes
  source review pass. Restored286 owning tests/docs, fmt and all-target
  clippy pass; no candidate storage/API is retained.
- **Source:** Private test configuration used
  `ChannelQueue { prefix: Option<OwnedBatchDrain<T>>, pending: OwnedBatchQueue<T> }`.
  Withdraw from a live prefix in place; otherwise drain pending locally, take
  one value and retain only a nonempty suffix. Recycle exhausted storage using
  the existing queue restore when untouched; otherwise keep exhausted storage
  until refill. Restore one refused head into the prefix, or pending's front
  slot when no prefix exists. Full/close drains take prefix and pending into
  one two-part exact FIFO iterator. The final private head helper has
  `#[inline]`, not forced inlining. Earlier forms always stored or moved the
  prefix per head. All source is retained in branch history and deleted from
  the selected tree; exact source/binary identities, all 166 rows and replay
  inputs are in [the packet index](../runs/resources-channel-head-rejection-2026-10-15.json).
- **Reopen when:** A concrete implementation preserves the common actual-signal
  singleton cost while eliminating repeated suffix work and qualifying the
  populated, notification, refusal, storage and full-drain controls. The existing
  data does not judge every possible queue design.

## General native inbox compaction and all-match buffer transfer

- **Idea:** Avoid replacement allocation in both native PID and registered-name
  selective drains. Keep every predicate decision before mutation, then compare
  (1) same-type into_iter.zip(decisions).filter_map.collect, (2) a single source
  iterator with captured decision iterator plus shrink_to(original_len), (3)
  uniform none/all shortcuts with the original mixed partition, and (4) the
  same shortcuts shrinking before all-match transfer. Every form is safe Rust
  and preserves both FIFO orders and exact message custody.
- **Verdict:** reject general compaction on common actual-carrier singleton
  CPU and retained-storage costs. Reject unbounded all-match transfer because
  it moves large spare backing to caller custody; rejecting only the empty
  queue's apparent footprint would miss that cost. Shrinking the transfer fixes
  retention but regresses common matched singleton delivery. Select only the
  no-match guard; matched/mixed replacement remains intentionally unchanged.
  This is a partial fix plus measured rejection, not a false-positive claim or
  backlog entry. No selector, representation variant or extra mutable field
  survives.
- **Evidence:** 2026-10-15, Intel hybrid Linux, default-feature owning-crate
  release peers against the current original partition. Each of 166 rows has
  seven pinned alternating A/A then seven A/B pairs, no concurrent Rust builds.
  Real 184-byte PID and 176-byte registered carriers use public drains/refill;
  none/prefix-half/all cases cover depths 1/64/4096, one/four independent owners
  and shared four-owner nonmatching queues. User instructions/cycles and actual
  child wait4 user+system CPU are retained. Timing includes setup, refill and
  retirement, not VM execution. Exact noncontiguous FIFO, payload, sender/token/
  priority metadata and predicate-panic recovery controls pass.

  Plain zip/filter_map compaction: matched singleton PID instructions
  +0.732%/+0.740%, cycles +8.156%/+8.535%, CPU +9.095%/+9.571%; registered
  instructions -0.096%/-0.099%, cycles +7.231%/+7.296%, CPU +9.206%/+8.758%.
  A/A CPU is within 0.655%. Registered nonmatching depth 64 CPU rises
  +7.019%/+6.919% (A/A -0.032%/-0.155%). Heaptrack removes one allocation
  and 11776/11264 requested bytes per depth-64 scan for both carrier kinds,
  including matched/mixed cases. Fewer allocations do not decide CPU.
  After a burst of 4096 leaves one residual, another nonmatching scan retains
  capacity 4096 instead of baseline 1: 753664/720896 shallow payload bytes
  instead of 184/176. This is retained capacity, not RSS or allocator residency.

  Single-source filter_map plus original capacity target: six common controls
  show PID matched singleton instructions -1.237%/-1.242%, cycles
  +6.312%/+6.037%, CPU +7.249%/+6.775%; registered instructions
  -1.464%/-1.468%, cycles +8.564%/+8.251%, CPU +9.107%/+9.050%.
  A/A CPU is within 0.241%. Registered nonmatching depth 64 improves
  12.113%/12.029% CPU. Sparse queue capacity matches baseline 1, but common
  matched delivery remains slower; stop without expanding that variant.

  Uniform unbounded transfer: all-match singleton CPU improves
  31.638–33.029%, but after a burst leaves one residual it returns capacity
  4096 to the caller versus baseline 4 (PID 753664 vs 736 returned payload
  bytes; registered 720896 vs 704). The census retains the returned vector
  while measuring the empty queue, then verifies its payload before drop.
  This changed lifetime is not accepted as free allocation removal.

  Uniform bounded transfer shrinks before all-match custody handoff: sparse
  returned capacity is 1, but ordinary singleton PID instructions
  +20.427%/+20.438%, cycles +5.226%/+5.702%, CPU +6.778%/+6.743%; registered
  instructions +22.192%/+22.184%, cycles +11.333%/+10.918%, CPU
  +12.172%/+12.057%. A/A CPU is within 0.379%. Large-queue gains do not
  justify that common-case resize cost or further growth-policy tuning.

  Selected no-match guard: independent nonmatching CPU -63.357% to -94.811%,
  shared nonmatching -76.553% to -91.288%; matched/mixed CPU -0.252% to
  +1.688%, accepted as a small added decision-scan cost. Only nonmatching
  depth-64 allocation slopes lose one request and 11776/11264 bytes;
  matched/mixed counts and bytes remain identical. Original sparse retained
  and returned capacity behavior remains. No application speedup is claimed.
- **Source:** Plain compaction consumes the original Vec via zip(selected),
  returning Some(message) for unselected entries and pushing selected entries
  into taken. Single-source form replaces zip with choices.next().expect for
  each original entry and shrinks the collected Vec to original_len.
  Uniform forms first check !selected.contains(true), shrink_to_fit the queue
  and return empty; all-match checks !selected.contains(false) then mem::take
  the queue. Bounded form shrink_to_fit's before that transfer. Mixed uses the
  original stable partition and replacement buffer. Current code deletes all
  compaction/all-match variants and retains only the no-match check, followed
  by the original matched/mixed implementation. Every path publishes exact
  queue depth under the original mutex; producer gauge behavior is unchanged.
  Exact source/tree and executable identities, all rows, allocation traces and
  diagnostics are in [the packet](../runs/resources-native-inbox-partition-2026-10-15.json).
- **Reopen when:** A simpler safe alternative beats the selected no-match guard
  plus original matched partition on actual singleton and populated carriers,
  with baseline-equivalent queue/returned custody and bounded spare storage.
  Vec::extract_if is excluded by the current MSRV 1.85; a deliberately changed
  MSRV may make it a fresh candidate, still requiring the same controls.

## Shared global native-recipe protocol atoms

- **Idea:** Replace the two per-attempt `Atom::from_utf8` source-name allocations
  in `cross_sched::OwnedMessageBuildRecipe` with clones from nine shared
  `LazyLock<erly_symbols::Atom>` owners. Keep destination admission unchanged.
- **Verdict:** slower.
- **Evidence:** On 2026-10-15, ordinary default-release owning-crate test binaries
  with the System allocator prepared actual populated socket-select and classic
  accept recipes, retained their source resources, and dropped the real plans.
  Against the current allocating implementation, every row used A/A then seven
  alternating A/B pairs, 250,000 total operations, CPU 2 for one owner or CPUs
  2–5 for four independent owners on the same x86-64 core PMU. The medians below
  are percentage deltas; CPU is actual wait4 user plus system time. No builds
  overlapped timing. Shared Arc clone/drop traffic plausibly explains the
  threaded cost; no coherence counter was isolated.

  | Recipe | Owners | Instructions | Cycles | CPU | A/A CPU |
  | --- | ---: | ---: | ---: | ---: | ---: |
  | Select | 1 | -10.242 | -4.726 | -5.273 | -0.385 |
  | Select | 4 | -10.239 | +36.191 | +40.329 | +0.204 |
  | Accepted | 1 | -10.081 | -4.077 | -4.024 | -0.232 |
  | Accepted | 4 | -10.075 | +57.150 | +64.226 | +0.085 |

- **Source:** Each protocol getter declared a static
  `LazyLock<Atom> = LazyLock::new(|| OwnedMessageBuildRecipe::atom(literal))`
  and returned `VALUE.clone()`. The nine literals were `$socket`, `add`, `del`,
  `select`, `abort`, `inet_async`, `ok`, `error` and `ready_input`; call sites
  selected the same literal as the baseline. The private prototype was removed;
  measured source remains in ancestry. Selected per-thread reuse avoids this
  shared preparation counter. The owning run record contains its actual
  canonical resolution/heap-publication controls and explicit accept-path trade.
- **Reopen when:** A different ownership design removes the shared clone/drop
  traffic and beats the current per-thread implementation in real populated,
  threaded preparation and materialization controls. Do not reopen merely on
  fewer instructions or single-thread allocation savings.

## Option-array HTTP field handles

- **Idea:** Replace `Vec<BuiltTerm>` scratch in binary HTTP and charlist
  completion with `[Option<BuiltTerm>; 3]`: at most unknown method plus two URI
  strings, or unknown header plus original name/value. Test consuming and
  borrowed flattened iterators, then qualify a separate borrowed binary-only
  cut with original charlist vectors.
- **Verdict:** slower on populated controls for both combined candidates;
  the independent binary-only cut also loses. Delete all Option-array peers
  and generic iterator helper. Selected code instead uses standard SmallVec
  for binary only, retaining original charlist vectors. The allocation finding
  is genuine; this is a measured candidate rejection without backlog deferral.
- **Evidence:** 2026-10-15, Intel Core Ultra 9 285HX/Linux. Ordinary
  default-release owning-crate test binaries, System allocator. Every row
  has seven alternating pinned A/A then seven A/B pairs, CPU 2 or 2–5 on one
  core PMU, no concurrent Rust builds. Each combined candidate has twenty rows:
  binary/charlist, zero/one/two/three short fields or a three fields with a 1,300-byte
  value, one/four independent owners. Each row performs 500,000 preparations.
  Charlist partial roots are actually built/published under a real heap owner
  before timing; exact field bytes, structural fingerprints with normalized
  resource identity, and final custody are checked. This is plan preparation,
  not HTTP throughput. CPU is wait4 user+system; hardware counters are userspace.

  | Candidate | Mode/fields | Owners | Instructions | Cycles | CPU | A/A CPU |
  | --- | --- | ---: | ---: | ---: | ---: | ---: |
  | Consuming | Binary/three short | 1 | -2.555 | +0.993 | +1.186 | -0.536 |
  | Consuming | Binary/three short | 4 | -2.553 | +1.422 | +1.523 | -0.221 |
  | Consuming | Binary/three long | 1 | -0.163 | +1.975 | +1.801 | -0.009 |
  | Consuming | Binary/three long | 4 | +1.463 | +2.928 | +2.928 | -0.091 |
  | Borrowed | Charlist/one short | 1 | -0.812 | +1.025 | +1.003 | -0.032 |
  | Borrowed | Charlist/one short | 4 | -1.067 | +2.347 | +2.348 | -0.083 |
  | Borrowed | Charlist/three long | 1 | -0.894 | +2.368 | +3.016 | +0.530 |
  | Borrowed | Charlist/three long | 4 | -0.889 | +2.338 | +2.653 | -0.229 |

  Some other rows improve or are inconclusive. In particular borrowed binary
  three-field single-owner +1.998% CPU has overlapping ranges and cycles -0.543%:
  that is not the rejection basis. A separate 18-row binary-only cut avoids
  assuming the charlist result applies to binary: empty binary CPU costs
  2.067%/1.624% (instructions -6.151%/-6.153%, cycles +1.637%/+1.813%, A/A
  CPU +0.465%/+0.321%). Its two-million-operation long-binary/four-owner
  repeat costs +2.874% CPU, +2.737% cycles, +1.123% instructions, A/A CPU -0.085%.
  Longer three-field/one-owner is +0.062% CPU (A/A -0.025%), not a rejection
  basis. Allocation traces confirm one 24-byte binary scratch request, or
  one 8/16/24-byte populated charlist request, removed by source; empty charlist
  has none. A few slope estimates have a one-call/116-byte whole-command offset.
  Returned plans, buffers, cons nodes and roots remain. No RSS benefit is claimed.
- **Source:** Binary fills three None slots by field ordinal. Charlist fills
  `fields[..built_count]` from the same root ordinals, then places the last cons
  tail at `built_count`. The private payload helper takes an iterator and keeps
  missing/surplus checks. Peer one passes `fields.into_iter().flatten()`;
  peer two passes `fields.iter().flatten().copied()`. The narrower peer uses
  that array only for binary and passes the original charlist Vec's borrowed
  iterator. Original vectors reserve before building fields and pass a slice.
  All peers already limit final bytes to `start..next_byte`, excluding the
  independently corrected old duplication bug. Measured source stays in ancestry.
- **Reopen when:** A different safe strategy beats the selected binary SmallVec
  and original charlist Vec on populated one/four-owner controls while retaining
  exact multi-slice bytes, complete roots and refusal custody. Allocation count
  or fewer instructions alone does not qualify it.

## SmallVec for HTTP charlist completion

- **Idea:** Use standard `SmallVec<[BuiltTerm; 3]>` for both binary and charlist
  field scratch, preserving `try_reserve_exact`, pushes and the original private
  payload helper's borrowed slice. Keep this safe API peer bounded to the same
  field-storage decision; stop after its independent binary cut is qualified.
- **Verdict:** slower on charlist controls. Retain the original charlist Vec;
  the independent binary-only SmallVec is selected after separate qualification.
- **Evidence:** 2026-10-15, Intel Core Ultra 9 285HX/Linux, ordinary
  default-release owning tests with the System allocator. Eight rows cover
  normal GET and known-header inputs in binary/charlist modes, one/four
  independent owners. Every row has seven pinned alternating A/A then seven
  A/B pairs, 500,000 total operations, CPUs 2 or 2–5 on one core PMU; no Rust
  builds overlap timing. Real partial roots, exact source bytes and final
  resource custody are checked. The vector baseline includes expanded ordinary
  request fixtures and the same already-locked SmallVec feature graph.
  Medians below are percentage deltas; CPU is wait4 user+system.

  | Mode/fixture | Owners | Instructions | Cycles | CPU | A/A CPU |
  | --- | ---: | ---: | ---: | ---: | ---: |
  | Charlist/GET | 1 | -1.125 | +0.575 | +0.408 | +0.235 |
  | Charlist/GET | 4 | -1.925 | +0.364 | +0.558 | -0.028 |
  | Charlist/known header | 1 | -1.507 | +0.465 | +0.965 | +0.216 |
  | Charlist/known header | 4 | -1.505 | +0.221 | +0.185 | -0.140 |

  Binary exploration improves GET CPU 0.553%/0.797% and header 1.539%/3.795%,
  motivating the independently frozen binary-only cut. Do not assume an HTTP
  mode mix to excuse charlist costs or use these exploratory binary numbers as
  the final production result. No application or RSS gain is claimed.
- **Source:** The only storage changes are two local declarations from
  `Vec::new()` to `smallvec::SmallVec::<[_; 3]>::new()`. Original fallible reserve,
  fill order, root ordinals, byte window and borrowed-slice payload checks stay
  unchanged. The test-only source peer and dev dependency are removed; only
  binary storage and its normal dependency survive in production.
- **Reopen when:** A charlist storage or construction change independently
  improves the current vector path with live partial roots and representative
  short/long fields. Do not infer that from binary-only gains.
