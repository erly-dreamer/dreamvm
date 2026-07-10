# Socket list-mode recv de-quadratic -- the GC reclaim `cell_at` walk, 2026-07-11

Lane SL (task #37). The passive `{mode, list}` framed recv was O(packet^2):
`rebaseline-2026-07-10-post-wave5.md` measured 1210 / 1980 / 3535 ins **per byte**
at 200K / 400K / 800K -- a per-byte cost that grows linearly with packet size is
the signature of a quadratic total. The rig row (`socket_recv_list`,
SOCK_PKTSIZE=1200000) read ~40x OTP; binary-mode recv is 0.57x (DREAM faster),
so the gap was purely the list-payload path.

The brief's hypothesis was per-segment charlist APPEND during framing reassembly.
**The profile said otherwise.** The quadratic is not in the socket / framing /
charlist code at all -- it is in the **garbage collector**, and it is a general
bug that hits any workload building a large cons structure. The socket list-mode
recv is just the poster child (it conses one cell per payload byte).

## Root cause -- `Region::cell_at(idx)` is O(slabs), swept O(cells) times

A young `Region` is a `Vec<Slab>`; each `Slab` holds `REGION_SLAB_CELLS = 4096`
cons cells (`dreamvm-term/src/arena_kernel.rs`). `Region::cell_at(idx)` finds the
`idx`-th cell by **walking the slab list from slab 0**, accumulating each slab's
`len()` until it reaches the slab containing `idx` -- O(slabs-before-idx) per call.

`reclaim_dead` (the C4 dead-boxed-payload reclamation, `dreamvm-gc/src/collector.rs`)
swept the whole from-space with `for i in 0..from_space.len() { from_space.cell_at(i) }`.
That is O(cells * slabs) = **O(cells^2 / 4096)**. A 1.2 MB list frame is ~1.2M
cons cells = ~293 slabs, so the average `cell_at` walk is ~146 slab hops, and the
sweep does ~1.2M * 146 hops.

Binary-mode recv allocates an `Arc`-boxed binary per frame (a handful of cons
cells total), so its from-space is a few slabs -- the quadratic never bites.
That asymmetry IS the binary-0.57x / list-40x split.

### Profile evidence (perf, release, list 400K x 50)

| pre-fix self-time | symbol |
| --- | --- |
| **67.27%** | `dreamvm_gc::collector::reclaim_dead` |
| 6.45% | `dreamvm_term::tagged::view` |
| 5.44% | `dreamvm_term::arena_kernel::Region::bump` |
| 4.37% | `Term::drop` |
| 2.76% | `deep_copy_word` |

Instrumenting `reclaim_dead` clinched it: the number of reclaim calls (111) and
total cells swept (20.09M at 200K, 40.09M at 400K -- exactly linear in packet
size) are the SAME shape regardless of packet size, but the run instructions are
quadratic. So the cost is **per-iteration**, not iteration count -- i.e. the
`cell_at` slab walk, whose depth grows with the region's slab count.

## The fix -- an O(n) slab-sequential cell iterator

`Region::cells()` yields every bumped cell in bump order by advancing one slab
cursor (`slabs.iter().flat_map(|s| (0..s.len()).map(|i| s.cell_at(i)))`) -- O(cells),
not O(cells * slabs). `Slab::cell_at(i)` is O(1) (`base.add(i)`), so the whole
sweep is linear. Routed through it:

- `reclaim_dead` -- the 67% hot path.
- `scan_region_for_foreign` (C9 missed-root finder, diagnostic).
- `verify_region_has_no_young_pointers_inner` (C11 verifier, `DREAMVM_GC_VERIFY`-gated).

The iterator visits the identical cells in the identical (bump) order, so the
drop-hook firing -- which cells get `on_term_dropped` and in what order -- is
byte-for-byte unchanged. This is a pure cost reduction, not a behaviour change.

`flip-OFF` (the snapshot collector) never calls `reclaim_dead` over a `Region`, so
it is untouched.

## Measurements (instructions:u, +S1, compiled `subsys_socket` fixture)

### Scaling triplet -- the quadratic flattens to constant per-byte

| packet | pre-fix ins/byte | post-fix ins/byte |
| --- | --- | --- |
| 200K | 1298 | 525 |
| 400K | 2022 | 468 |
| 800K | 3556 | 439 |

Per-byte was growing (quadratic); it is now flat/declining (linear, boot
amortizing). Total instructions at 800K: 142.3B -> 17.58B (**8.1x**).

### Interleaved A/B (pre-fix vs post-fix binary, 400K x 50, r3)

| mode | pre-fix | post-fix | delta |
| --- | --- | --- | --- |
| binary | 1.767B | 1.767B | **-0.0%** (byte-identical -- no regression) |
| list | 40.451B | 9.360B | **-76.9%** |

Binary mode is provably unaffected: it conses almost nothing, so `reclaim_dead`
was never on its hot path.

### Rig row (SOCK_PKTSIZE=1200000, boot-subtracted vs OTP 29.0.1)

| row | pre-fix DREAM (raw) | post-fix DREAM | OTP | post-fix ratio |
| --- | --- | --- | --- | --- |
| socket_recv_binary | 2.179B (0.57x) | 2.179B | 3.814B | **0.57x** (DREAM faster, unchanged) |
| socket_recv_list | 306.56B raw (~37-40x) | 24.958B | 7.516B | **3.32x** |

At the rig size the raw win is **11.9x** (306.56B -> 25.80B, 91.6%). The list row
drops from ~40x OTP to **3.32x**, and the ratio is now a CONSTANT (flat per-byte)
rather than growing with packet size -- the "no surprises" quadratic is gone.

## Correctness

- CRC byte-match OTP 29.0.1 on every list row (200K/400K/800K/1.2M): DREAM ==
  OTP checksum (e.g. 400K x 50 -> `3037541691` both).
- Leak guardrails green (`dream_inet_recv_list_leak`, `--run-ignored`, release):
  `dream_recv_list_mode_does_not_leak_across_rounds` +
  `dream_active_list_mode_does_not_leak_across_rounds` -- the fix preserves the
  in-region cons (leak-free) discipline; it only changes how the sweep iterates.
- Framing parity: `dream_inet_packet_framing_getstat_diff` (both).
- Eval-path + sustained-stream differentials:
  `dream_eval_path_stream_matches_otp_both_front_doors`,
  `dream_gentcp_sustained_stream_matches_otp`.
- `dreamvm-gc` 50 (default) + 60 (`unsafe-arena`); `dreamvm-term` 457 (default) +
  423 (`unsafe-arena`), incl. a new `cells_yields_every_bumped_cell_in_order_across_slabs`.
- `just gate` (fmt / clippy -D warnings / check-layers / 328 fixtures /
  trace-oracle) green.
- Full-workspace nextest: 4822 passed; the two full-VM signal/logger differentials
  that flaked under the 9700-test parallel DEBUG load
  (`self_exit_signal_matches_otp`, `dream_sasl_reports_route_through_supervised_logger_like_otp`)
  PASS in isolation (release) -- timing-sensitive process-exit / logger-routing
  differentials, unrelated to the GC sweep (which preserves cell order).

## Remaining constant-factor -- the double-build (NOT taken here)

Post-fix profile top is now the redundant SECOND build of the charlist:
`Region::bump` (18.96%) + `deep_copy_word` (6.14%). The recv trap builds the
`{ok, Charlist}` in-region during the resume poll (`trap_io_build`), then
`resume_completed_traps` does `result.copy_into(Arena::for_region(..))` -- a full
second in-region rebuild of the same charlist (`drain.rs`). This is the
documented **#37 single-build refinement** (`trap-result-leak-fix-2026-07-10.md`:
"collapse the resume-poll build + `for_region` copy into ONE in-region build; skip
the copy when the poll built in-region"). Eliding it safely would roughly halve
the list cost (~3.32x -> ~1.7x) AND halve `reclaim_dead`'s linear residual (less
garbage), but it sits on the `copy_into` cross-process-UAF boundary the
socket-bulk-levers / leak-fix docs repeatedly flag as out of a socket lane's risk
budget: the copy is REQUIRED for cross-process trap replies (`io:get_line` /
`process_info` built in the OWNER's region), so the elision must be conditional
and provably safe (e.g. a conservative `first_foreign_cons`-style
region-membership check, or a wide trap-type "already homed" flag). Natural home:
the GC / scheduler lane, alongside #46 / #59.

## Breakthrough-watch -- the quadratic mechanism is SHARED

The `for idx in 0..len { region.cell_at(idx) }` pattern is the same O(cells^2)
landmine everywhere it appears. Fixed here: `reclaim_dead`, `scan_region_for_foreign`,
`verify_region_has_no_young_pointers_inner`. **STILL PRESENT** (flagged, not
touched -- the delicate Cheney core): the to-space scan in
`cheney_collect_with_start` (`collector.rs:449-467`) loops
`while scan_idx < to_space.len() { to_space.cell_at(scan_idx) }` with a growing
`scan_idx`, so promoting a large LIVE cons structure into to-space is O(survivors^2).
It does NOT bite the socket recv (each list is discarded, so few survivors -- the
post-fix per-byte is flat), but it is a latent quadratic for a workload that
builds a large list and keeps it live across a GC. That is exactly **task #46**
(Region::len O(1) cache in cheney_collect): the scan needs an O(1) advancing
cursor (slab_idx, local_idx) for both `to_space.len()` and `cell_at(scan_idx)`,
not a per-iteration slab walk. Recommend #46 absorb the `cell_at` half.

## Unlock -- the rig row can now grow

The `socket_recv_list` row was pinned at SOCK_PKTSIZE=1200000 partly because the
quadratic made larger frames pathologically slow (306B ins at 1.2 MB). With the
per-byte cost now flat, larger frames are cheap and linear -- the row can grow its
packet size for a wider bulk signal (the eval-path depth deadlock that also capped
it was separately fixed, see `trap-slot-unification-2026-07-11.md`).
