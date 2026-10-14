# dreamvm-resources rejected performance changes

## Port profile journal pending-edge hints

- **Idea:** Add a private AtomicBool queued-edge hint to
  `src/port_profile.rs::PortProfileJournal`, letting `front` return on an
  Acquire false load before taking its mutex. The queue remains authoritative;
  only actual queued edges affect the hint, never reserved credits. Compare
  stores after every queue mutation with stores only at empty/nonempty
  boundaries (an already empty explicit pop also stores false).
- **Verdict:** inconclusive for scheduler use. Both candidates are slower
  under the measured busy-poll worker control, but its owner spins on an empty
  journal. A faster empty check changes polling frequency and CPU consumption;
  these rows do not isolate publication cost or represent a parked owner.
  The original journal remains restored. Requalification with the real Notify
  protocol is required before resolving this finding. No backlog deferral or
  runtime selector.
- **Evidence:** Measured 2026-10-14 against the then-current ordinary journal
  on the integration/rust-beam-runtime base, default-feature release on Intel
  hybrid Linux. Each row runs seven pinned interleaved A/A pairs first, then
  seven pinned interleaved A/B pairs. One/four sole table drains use cores 2 or
  2..5; worker controls add one actual producer per table, using 2/3 or 0..7
  on the same cpu_core PMU. The runner refuses partially scheduled counters;
  a mixed-PMU warmup attempt supplied no accepted sample. No Rust builds
  overlap timing. Counters are instructions:u/cycles:u; CPU is actual child
  wait4 user+system time, including child setup/retirement. Hardware counters and raw perf task-clock
  include the common Python wrapper; child wait4 CPU excludes wrapper CPU. Empty
  performs 10 m total probes, populated 3 m retained-edge peeks, traffic 500 k
  complete capture/drain operations, worker 250 k operations; divide evenly
  across four independent journals in four-table rows. FIFO sequences, port
  identities, active/inactive edges, work digest and zero remaining credits
  are checked. These isolate real owning operations, not application speed.

| Hint stores | Work | Tables | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| every event | empty | 1 | -17.151 | -84.036 | -90.699 | +0.143 |
| every event | empty | 4 | -17.163 | -84.164 | -90.143 | -0.013 |
| every event | populated | 1 | +9.537 | +1.708 | +1.326 | -0.555 |
| every event | populated | 4 | +9.537 | +1.480 | +2.017 | +0.406 |
| every event | traffic | 1 | +0.664 | -3.077 | -3.291 | +0.334 |
| every event | traffic | 4 | +0.670 | -3.197 | -3.709 | +0.108 |
| every event | worker | 1 | -0.200 | +17.195 | +2.635 | -4.872 |
| every event | worker | 4 | +4.624 | +22.484 | +15.563 | -2.237 |
| queue boundary | empty | 1 | -22.875 | -84.358 | -90.856 | +0.169 |
| queue boundary | empty | 4 | -22.880 | -84.407 | -90.300 | +0.176 |
| queue boundary | populated | 1 | +5.729 | +3.143 | +3.300 | +0.006 |
| queue boundary | populated | 4 | +5.718 | +2.851 | +3.378 | +0.087 |
| queue boundary | traffic | 1 | +4.098 | -2.084 | -2.222 | +1.062 |
| queue boundary | traffic | 4 | +4.099 | -2.191 | -2.259 | -0.101 |
| queue boundary | worker | 1 | +6.699 | +37.184 | +17.553 | -2.200 |
| queue boundary | worker | 4 | +6.876 | +28.527 | +14.298 | -3.611 |

  Under busy polling, four worker pairs regress 15.563%/14.298% CPU and 22.484%/28.527% cycles;
  A/A CPU is-2.237%/-3.611%. The second candidate also regresses a single
  worker pair 17.553% CPU (A/A -2.200%). The first single-pair CPU result
  (+2.635%, A/A -4.872%) is noisy and not independently decisive. Empty
  gains alone do not decide the derived-state trade. The earlier attribution
  to active publication was too strong: an empty consumer uses spin_loop,
  and this control omits the actual Notify wait. Requalify with an enabled
  Notified before front(), awaiting on empty, and preserve these rows as
  busy-poll stress evidence. The recorded counters remain valid for that scope.
  Five release journal tests passed, covering reserved/disabled capture,
  deterministic storage refusal, callback unwind and enabled-owner wake
  progress. No coherence bug found by fresh-eyes review; no production
  storage/allocation change retained.
- **Source:** Private test configuration added `pending: AtomicBool` initialized
  false. `front`: `if !pending.load(Acquire) { return None; }`, then original
  lock/peek. Capture pushes first, stores true with Release before notify.
  Pop removes first, stores `!events.is_empty()` with Release. Close similarly
  updates before each cancel callback. The second version stores true only
  when length becomes 1 and false only when empty. Every update remains under
  the original mutex. Both variants/harnesses are deleted; exact commit/tree
  and executable identities and all 16 raw rows are preserved in
  [the packet](../runs/resources-port-profile-hints-2026-10-14.json).
- **Reopen when:** Now: qualify the original candidates with a parked owner
  using the journal's actual Notify protocol, alongside the existing empty,
  populated and capture/drain controls. A revised hint can also qualify on
  those controls; no whole-application benchmark gate is inferred.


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
