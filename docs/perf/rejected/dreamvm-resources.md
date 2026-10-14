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
  worker pair 17.553% CPU (A/A-2.200%). The first single-pair CPU result
  (+2.635%, A/A-4.872%) is noisy and not independently decisive. Empty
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
