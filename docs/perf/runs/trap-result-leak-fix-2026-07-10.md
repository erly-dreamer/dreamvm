# Trap-result / off-slot list-mode leak fix -- 2026-07-10

Lane LK. The P0 from `socket-bulk-levers-2026-07-10.md`: a `{mode, list}`
socket recv leaks its ENTIRE payload, unboundedly, under the C4 `unsafe-arena`
flip (the default release build). Fixed at the class boundary (the trap-delivery
and active-delivery seams), not just the socket instance.

## Root cause -- two off-region cons builds, both with a no-op `Drop`

Under the C4 flip a cons cell's `Drop` is a TOTAL no-op (`tagged.rs::drop_word`,
`TAG_CONS` arm): cons cells are reclaimed ONLY by the Cheney GC when they live
inside a process's young `Region`. `cons_alloc` bumps that region only when a
real region pointer is installed in the `current_arena` thread-local; with none
installed (`null`/`copy_into_sentinel()`) it falls back to an immortal `Box`-RAII
cell the GC never touches. Binary payloads are `Arc`-boxed and freed on drop --
only CONS spines leak.

A list-mode recv payload strands cons cells at TWO off-region sites:

- **S1 -- off-slot build.** The recv trap future ran `bytes_to_charlist` on a
  tokio worker with no process arena installed; the active-mode reader task
  (`drain_active` / the ssl reader) did the same and shipped the pre-built
  charlist in `SocketMessage::Framed`. Immortal at construction.
- **S2 -- resume rebuild.** `resume_completed_traps` deep-copied EVERY trap
  result through `copy_into(&mut Arena::off_heap())`, re-stranding any cons
  (`off_heap()` installs `copy_into_sentinel()`, forcing the `Box` fallback).

Measured (2 MiB list recv looped with `garbage_collect` each round): ~122
MiB/round, unbounded. `erlang:garbage_collect/0` does not help -- it collects the
young region, not off-region `Box` cons. Latent because every real consumer
(ranch/cowboy/Phoenix/ssh) uses binary mode.

## The fix

At the trap-delivery boundary (the general S2 fix) plus the off-slot producers
(the S1 instances). The move everywhere: carry RAW BYTES across the off-slot
boundary and cons the charlist IN-SLOT, on the target process's young `Region`,
where the Cheney GC reclaims it.

1. **`resume_completed_traps` (S2, general).** Installs the RESUMING process's
   young `Region` as the current arena around the trap-future poll, and homes the
   result into that region via `copy_into(Arena::for_region(..))` instead of
   `off_heap`. Every trap result now lands GC-reclaimable -- closing S2 for the
   whole class (including the `io:get_line` / `process_info` in-slot-built list
   replies that merely CROSSED this boundary). The process is parked
   (`TrapWaiting`), so the scheduler thread holds the only `&mut` to its
   `ProcessHeap` (`Send + !Sync`); the bump is race-free, mirroring
   `copy_message_home`'s parked-receiver copy.
2. **`trap_io_build` (S1, passive recv).** A trap wrapper that SPLITS the async
   I/O (spawned on a worker) from the result-term BUILD, which runs in the OUTER
   future the scheduler polls at resume -- with the region installed by (1). So a
   list-mode charlist is consed on the resuming process's region, not off-slot.
   `gen_tcp` / `ssl` / `gen_udp` passive recv (all modes, `/2` and `/3`) route
   through it.
3. **`FramedList` + owner-region install (S1, active recv).** A new
   `SocketMessage::FramedList(Vec<u8>)` carries a de-framed list payload as raw
   bytes; the `gen_tcp`/`ssl` active readers emit it for list mode instead of a
   pre-built charlist; `message_term` renders it as `{tcp|ssl, S, Charlist}`;
   and `deliver_async_io_messages` installs the OWNER's region around
   `message_term` so that charlist (and the existing `Datagram` list-mode
   charlist) is consed GC-reclaimable. Additive -- binary/http framings keep
   `Framed` (Arc binary / bounded tuple), so the delicate binary-framing path and
   its tests are untouched.

flip-OFF (the default reference collector) is byte-identical: `copy_into` is
`clone`, and `young_region_ptr`/`set_current_arena`/`for_region` compile out.

A recv result now builds in-region during the resume poll and is then re-homed by
(1)'s `copy_into` -- a bounded, GC-reclaimable transient (two in-region builds,
same instruction cost as the old two off-region builds, now leak-free).
Collapsing that second copy to reach a SINGLE build is the #37 perf refinement,
orthogonal to this leak fix.

## Class inventory -- every off-slot / off-heap-escaped cons producer

`FIXED` = closed by this change. `SAFE` = no unbounded off-region cons (bounded /
binary / immediate). `FOLLOW-UP` = same class, still open, recipe below.

### Trap-future results (resolve through `resume_completed_traps`, S2 seam)

| producer | result shape | leak class | status |
| --- | --- | --- | --- |
| `gen_tcp:recv/2,3` (list/http) | `{ok, Charlist}` | S1 off-slot + S2 | **FIXED** (`trap_io_build`) |
| `gen_udp:recv/2,3` (list) | `{ok, {IP,Port,Charlist}}` | S1 off-slot + S2 | **FIXED** (`trap_io_build`) |
| `ssl:recv/2,3` (list) | `{ok, Charlist}` | S1 off-slot + S2 | **FIXED** (`trap_io_build`) |
| any trap result crossing resume (`io:get_line`/`get_chars` charlist, `process_info` messages/dictionary/links list, sibling introspect list) | list | S2 only (built in-slot in the OWNER's region) | **FIXED** (S2 `for_region` homing) |
| `pg:get_members/2`, `pg:get_local_members/2` | `[pid()]` | S1 off-slot (list SPINE on the pg worker) + S2 | **FOLLOW-UP** -- S2 half now homed; S1 spine still off-slot |
| `pg:which_groups/1` | `[group()]` (+ user list keys) | S1 off-slot + S2 | **FOLLOW-UP** (S2 homed; S1 spine open) |
| `inet:getaddr(s)`, `gethostbyname/addr`, `net:getaddrinfo` | `{ok,[ip()]}` / hostent charlists | S1 off-slot, BOUNDED (addr/name count) + S2 | **FOLLOW-UP**, minor (bounded per lookup) |
| `file:pread` multi (`{ok,[Bin]}`) | list SPINE of binaries | S1 off-slot, BOUNDED (request count) + S2 | **FOLLOW-UP**, minor |
| `gen_tcp/udp/ssl:accept/connect/send/close/shutdown`; `prim_socket:*` (binary-only); `file:*` writes/sync; `port_command`; `connect_node`; all binary-mode recv | `{ok,Socket}` / `ok` / `{error,atom}` / `{ok,Bin}` | none (bounded / binary / atom) | **SAFE** |

### Active-mode / channel delivery (through `deliver_async_io_messages`, S1 seam)

| producer | payload | leak class | status |
| --- | --- | --- | --- |
| TCP active raw/length/line list | `{tcp,S,Charlist}` | S1 (reader task) | **FIXED** (`FramedList` + owner-region install) |
| SSL active list | `{ssl,S,Charlist}` | S1 (TLS reader) | **FIXED** (`FramedList`) |
| UDP active list | `{udp,S,IP,Port,Charlist}` | S1 (`message_term`, no arena) | **FIXED** (owner-region install; the charlist was already built in `message_term`) |
| TCP/SSL active HTTP list (`http`, not `http_bin`) | http-string charlists in the parsed tuple | S1 (reader task pre-builds the tuple) | **FOLLOW-UP** -- keeps the `Framed` pre-built-tuple path; needs a `packet, http` deferral |
| Port active data/line list, ram_file reply | `{Port,{data,Charlist}}` | S1 (`port_message_term`, no arena) | **FOLLOW-UP** -- port loop needs the same owner-region install (`ram_reply_payload` / `port_data_payload`) |
| TCP/SSL/UDP binary + close/error/addr | `{tcp,S,Bin}` / `{tcp_closed,S}` / IP tuple | none (binary/atom/int) | **SAFE** |

### Other `copy_into(off_heap)` cross-boundary escapes (Table C, not trap results)

`process_info` cross-sched key replies (`drain.rs:570/596`), dying-process
return/reason (`mod.rs`), cross-node `!` (`table.rs`), cross-scheduler
send/signal transients, `SpawnIntent` args, `off_heap`-mode mailbox: these copy
into `off_heap` and leak if the term carries unbounded cons. They are a SEPARATE
seam from the trap boundary (they home into shared/table-owned state, not a
single resuming process), so they are OUT of this lane's fix; flagged as a
distinct follow-up. Bounded escapes (`label`, seq_trace token) are minor.

## Proof

### RSS -- `dreamvm escript`, `{mode,list}` recv loop, GC each round, 128 KiB payload

| path | mid->end growth BEFORE | mid->end growth AFTER | binary control |
| --- | --- | --- | --- |
| passive `gen_tcp:recv` (24 rounds) | +90116 kB (~88 MiB) | +0..4 kB | +0..12 kB |
| active `{active,true}` list (24 rounds) | +43836 kB (~44 MiB) | +128 kB | +1408 kB (jitter) |

Both list-mode paths now track the flat binary control. Bulk re-measure (50 x
200 KiB = 10 MiB, VmRSS): list `330932 -> 340548 kB` (flat), wall 1.19s; binary
`330680 -> 332692 kB` (flat), wall 0.91s -- no regression, no cliff. List-mode
active delivery still yields a proper charlist (`is_list = true`,
`"hello world"` byte-fidelity).

### Regression tests (committed)

`crates/dreamvm-cli/tests/dream_inet_recv_list_leak.rs`:
`dream_recv_list_mode_does_not_leak_across_rounds` (RED on main: +90 MiB) and
`dream_active_list_mode_does_not_leak_across_rounds`, both green; a 24 MiB
within-run growth bound catches the unbounded leak, binary control reported.

### Validation matrix

- **Both GC modes:** `dreamvm-gc` + `dreamvm-term` clean flip-OFF and flip-ON
  (the lone `--release` "failure" is `debug_assert_off_heap_panics`, a
  should-panic on a `debug_assert!` that no-ops in release; green in debug, its
  normal profile -- unrelated to this change).
- **Unit:** `dreamvm-bif-inet` 284, `dreamvm-bif-ssl` 174, `dreamvm-resources`
  full; the two active-framing unit tests updated for `FramedList`.
- **Trap family (unsafe-arena):** `async_bif_trap` (12), `pending_trap_resume`
  (1), `cross_sched_process_info_resume` (8, the S2 cross-process reply path),
  `async_io_delivery` (9, the active seam). `interp` oracle (2 sweeps). `zstd`
  differential (11) + zlib roundtrip on the release binary (dirty-BIF trap
  through the resume path).
- **ASan (`-Zsanitizer=address`, the arc-A UAF gate):** `trace_config_uaf`
  rig -- all 5 sites survived. Passive + active list recv paths -- NO
  use-after-free, escripts ran to completion, active list charlist correct.
- **Consumers / framing parity:** Bandit real HTTP cycle (active-mode
  ranch/cowboy accept-then-serve, 43s), `dream_inet_packet_framing_getstat_diff`
  (2), ssh pubkey auth (3, the ssl recv path).
- `cargo test --workspace --no-run` (exit 0); `just gate` (fmt/clippy/layers/328
  fixtures/trace-oracle) green.

## Follow-ups (same class, out of this lane)

- **#37 single-build perf:** collapse the resume-poll build + `for_region` copy
  into ONE in-region build (skip the copy when the poll built in-region).
  Unblocked: the list row is now leak-free, so a batch/single-build consing
  lever can land without entrenching a leak.
- **pg list spines** (`get_members`/`which_groups`): route the pg trap through a
  `trap_io_build`-style split so the pid/group list cons in-slot at resume.
- **HTTP active-mode charlists** (`packet, http` in `http` not `http_bin`):
  defer the parsed-tuple string build off the reader task.
- **Port active list-mode** (`port_data_payload` / `ram_reply_payload`): the port
  loop in `deliver_async_io_messages` needs the same owner-region install the
  socket loop now has.
- **Table C `off_heap` escapes:** the cross-sched / dying-process / cross-node
  copies that home into shared state -- a separate seam (they cannot target a
  single resuming process's region); audit for unbounded-cons payloads.
