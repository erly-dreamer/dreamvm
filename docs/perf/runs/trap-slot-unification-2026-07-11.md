# Trap-slot unification + file/pg completion wake + bounded spine close-out -- 2026-07-11

Lane FP (tasks #52 + #53). Consolidates the trap-completion slot+wake
discipline into ONE shared helper in `dreamvm-bif-inet`, routes the file / pg /
sendfile / copy producers through it, and closes the remaining bounded off-slot
list-spine rows from the `trap-result-leak-fix-2026-07-10.md` class table.

## Headline finding -- the premise was wrong; the fix is still worth landing

The brief and `eval-path-wedge-fix-2026-07-10.md` posited that the file/pg trap
producers carry a **latched-`JoinHandle`** race that "wedges the process
forever" on a slow filesystem / slow pg query. **That does not reproduce in the
pinned tokio (1.52.3).** A direct probe (spawn AND spawn_blocking JoinHandles,
first-polled mid-flight with a noop waker, then re-polled after completion with
a `will_wake`-identical noop waker -- exactly the `resume_completed_traps`
shape) returns `Poll::Ready` on the second poll every time. `can_read_output`
checks the COMPLETE bit before the waker `will_wake` short-circuit, so a re-poll
after the task finishes always re-reads the result. The eval-path doc's "22,448
stale Pendings with `is_finished()==true`" mechanism is not observable here.

And there is no indefinite hang to fix: every scheduler park path is **bounded**.
`park_for_io(10)`'s `select!` always includes a `sleep(max_wait_ms)` arm (10 ms),
and the boot-eval driver's `has_trap_waiting` branch `park_idle(1)`-retries every
1 ms up to the 30 s budget. A completed file/pg trap therefore resumes within
~10 ms (daemon idle) / ~1 ms (boot-eval) via the backstop, not "never."

**What IS real:** the socket trap path fires `socket_delivery::waker()` on
completion so a parked scheduler re-polls within one loop trip; the file/pg
producers fired NO completion wake, so their completions waited out that
backstop. That is a **promptness / latency gap** (up to ~10 ms per idle-parked
file/pg trap completion), not a wedge. The store-before-wake slot is the correct
mechanism to fire that wake safely (store the result, THEN wake, and resolve the
trap future off the slot). So the consolidation lands with an honest framing:
**prompt completion wake (parity with sockets) + dissolve the trap_io /
trap_io_build lock-step + close the bounded list-spine leaks** -- not a
"JoinHandle latch hang" fix. Recommend the eval-path doc's "wedges forever"
language be corrected to "waits out the park backstop (bounded)."

## Shared-helper design

**Home: `dreamvm-bif-inet/src/trap.rs`, NOT `dreamvm-resources`.** The brief
suggested `dreamvm-resources` "unless you find a hard blocker." The blocker is
hard: `dreamvm-resources` is layer-5 **sans-IO** by ADR 0002 (its own
`socket_delivery.rs` doc: "No tokio, no sockets, no `.await`"), and it carries no
`tokio` / `dreamvm-error` dependency. The trap helper needs
`tokio::runtime::Handle` + `spawn`/`spawn_blocking` and returns `NativeOutcome`.
`dreamvm-bif-inet` is already the de-facto home -- `dreamvm-bif-ssl` re-uses its
`trap_io`, and `dreamvm-bif-file` AND `dreamvm-bif-pg` already depend on it (both
Cargo.toml files cite "the shared K1 blocking-I/O trap helper"). Routing through
it adds ZERO new dependency edges (`check-layers` green).

The three primitives, all in `trap.rs`, single-visibility-point for the seam:

- `store_and_wake<T>(slot, wake, data)` -- the store-BEFORE-wake ordering, once.
- `finish_slot_trap<T,B>(slot, join_handle, guard, build, dead)` -- the anti-latch
  `poll_fn` core: resolves off the slot; `dead()` on task-died-without-fill;
  `CancelOnDrop` guard captured for the `prim_file` cancel-on-drop lifecycle.
- `trap_future_with<F,T,B>(io, build, dead)` -- the future-spawn arm (spawn +
  store_and_wake + off-slot `block_on` fallback + badarg-without-runtime).
- `trap_blocking_slot<T,OP,B>(handle, op, guard, build)` -- the `spawn_blocking`
  arm for `prim_file` (fixed `{error,closed}` dead); the file crate keeps its
  runtime-flavour gate + inline fallback + token creation around it.

`trap_io` and `trap_io_build` collapse to two-line wrappers over
`trap_future_with`, so **the lock-step that crossed once before dissolves into
the helper** (the brief's ideal outcome). `closed_dead` (`{error,closed}`) is
shared; `pg` supplies its own `pg_badarg_dead`.

Producers routed through the seam:

| producer | crate | arm | build |
| --- | --- | --- | --- |
| `gen_tcp`/`ssl`/`gen_udp` recv/send/accept/connect | inet/ssl | `trap_future_with` | identity / in-slot charlist (unchanged) |
| `prim_file:sync/datasync/advise/allocate/pread3/pwrite/ipread` | file | `trap_blocking_slot` (identity) | identity |
| `prim_file:pread/2` (multi) | file | `trap_blocking_slot` (build) | `{ok,[eof|Bin]}` list cons **in-slot** |
| `prim_file:sendfile/8`, `copy/3` | file | `trap_io` | identity |
| `pg:which_groups/get_members/get_local_members` | pg | `trap_future_with` | pid/group list cons **in-slot** |

## Failing-test-first

`crates/dreamvm-bif-file/src/trap.rs::cancellable_trap_completion_pokes_delivery_waker`.
A completing cancellable file trap must poke the socket-delivery waker (the
prompt-resume seam). RED before the fix (the old cancellable path fired no
wake -- observer never set, asserts after a 3 s bound); GREEN after (the shared
`trap_blocking_slot` fires it). Mirror on the future path:
`dreamvm-bif-inet/src/trap.rs::trap_future_completion_pokes_delivery_waker` +
`trap_future_resolves_after_midflight_poll` + `dead_arm_surfaces_on_task_panic`.

(A "latch" reproduction was attempted first and DISCARDED: it passed against the
unfixed code -- "a test that would've passed without the fix proves nothing" --
which is what led to the tokio probe and the premise correction above.)

## Class inventory -- rows closed by this lane

Updates to `trap-result-leak-fix-2026-07-10.md`'s table. `FIXED` = closed here.

### Trap-future results (S1 producer-side split)

| producer | leak class | status |
| --- | --- | --- |
| `pg:get_members/2`, `get_local_members/2` (`[pid()]`) | S1 off-slot list spine | **FIXED** (`trap_future_with` build-split; cons in-slot at resume) |
| `pg:which_groups/1` (`[group()]`) | S1 off-slot list spine | **FIXED** (same) |
| `file:pread/2` multi (`{ok,[eof|Bin]}`) | S1 off-slot list spine, bounded | **FIXED** (`trap_blocking_slot` build-split) |
| `inet:getaddr(s)`/`getaddr(s)_tm` name path (`{ok,[ip()]}`) | S1 off-slot, bounded | **FIXED** (`trap_io_build` split) |
| `inet:gethostbyname/1,2,3` + `_tm` resolve path (hostent) | S1 off-slot, bounded | **FIXED** (`trap_io_build` split) |
| `net:getaddrinfo` (`prim_net:getaddrinfo/2`, `[address_info()]`) | S1 off-slot, bounded | **FIXED** (`trap_io_build` split) |

Note: `pg` **host_dispatch** (`get_members`/`which_groups`/`monitor*` overlay)
was already SAFE -- those run synchronously (`NativeOutcome::Return`) on the
scheduler thread with the process region installed, so their list cons is
in-region already. Only the `dispatch.rs` **client-RPC** trap path built off-slot.

### Active-mode / channel delivery (S1 owner-region install)

| producer | leak class | status |
| --- | --- | --- |
| Port active data/line list, ram_file reply (`{Port,{data,Charlist}}`) | S1 (`port_message_term`, no arena) | **FIXED** (owner-region install in `deliver_async_io_messages`, mirroring the socket loop) |
| TCP/SSL active HTTP list (`packet http`, not `http_bin`) | S1 (reader task pre-builds the tuple) | **FOLLOW-UP (deferred, rationale below)** |

Confirmed via `dreamvm-term/src/tagged.rs`: only `TAG_CONS` has a no-op `Drop`
(GC-only reclaim) -- `TAG_BOXED` tuples/binaries are Box/Arc-freed on drop. So
only the list **spine** leaks off-region; single-result tuple results
(`pread3`'s `{ok,Bin}`, `ipread`'s nested tuple) are already safe, and the
identity-build for them is a no-op change in leak behaviour.

## HTTP active-mode charlists -- DEFERRED (documented, not chased)

The `{packet, http}` (charlist, not `http_bin`) active reader parses HTTP with a
STATEFUL per-descriptor `http_state` on the reader task and builds the
`{http_request,...}` tuple (with charlist fields) THERE, emitting
`Framed{http:true}`. Deferring that build to `message_term` needs a new owned
intermediate variant carrying the parsed line as bytes + moving the tuple build
in-slot (the `FramedList` template, but stateful). That touches the delicate
active-framing path the leak-fix doc deliberately kept untouched, for a
**bounded** leak (HTTP request/status/header lines, per message) that only hits
`{packet, http}` charlist mode -- every real consumer (Bandit / Cowboy / Phoenix
/ ssh) uses binary or `http_bin`. Risk vs. bounded payoff says defer to a
dedicated follow-up lane, not fold it into this correctness pass. It is the sole
remaining open row.

## Validation (846 tests, all green)

- `just gate` inputs: `cargo fmt --check --all` clean; clippy `-D warnings` on
  `dreamvm-bif-inet` / `-file` / `-pg` (all-targets) AND `dreamvm-sched --features
  unsafe-arena --lib` (covers the `#[cfg(feature="unsafe-arena")]` port
  region-install block) clean; `cargo xtask check-layers: ok`.
- Unit (788): `dreamvm-bif-inet`, `-ssl`, `-file`, `-pg`, `-resources`.
- Trap family (30, sched): `async_bif_trap`, `pending_trap_resume`,
  `cross_sched_process_info_resume`, `async_io_delivery` (incl. the port
  active-mode `{Port,{data,Charlist}}` / line-mode delivery tests).
- Two execution modes + liveness (13, dreamvm): `beam_lib_epp_lint_diff` (sync
  no-runtime), `top_level_trapping_tail_call` + `spawned_fun_trapping_tail_call`
  (file traps across modes), `tcp_active_*` + `tls_acceptor_failed_handshake_
  liveness` (socket trap path via the shared helper), `zstd_registration`.
- Dirty-CPU cancellable path (11): `dreamvm-test::zstd_diff` (the consolidated
  `trap_blocking_slot` path). Plus the file `kill_storm_checkpointing_closures_
  bail_promptly` gate (cancel-on-drop preserved through the shared `poll_fn`).
- Leak + differential (4, dreamvm-cli, `--run-ignored --test-threads 1`):
  `dream_recv_list_mode_does_not_leak_across_rounds` +
  `dream_active_list_mode_does_not_leak_across_rounds` (socket recv/active
  list-mode leak-free via the consolidated `trap_io_build`);
  `dream_eval_path_stream_matches_otp_both_front_doors` +
  `dream_gentcp_sustained_stream_matches_otp` (socket eval-path / sustained
  stream byte-match OTP 29 through the shared seam).

## Notes for adjacent lanes (#56, #37, perf verdicts)

Handed over from a team-lead heads-up while in this seam; NOT fixed here.

- **#56 (TLS bulk 768 KiB `{error,closed}` mid-stream) -- dead-arm masking,
  addressed.** The shared `finish_slot_trap` dead arm synthesises the SAME
  `{error,closed}` a real peer close yields when a spawned trap task ends
  WITHOUT filling its slot (panic/abort). That could mask a dying `ssl` reader
  task as an orderly close -- exactly the #56 shape if a reader ever dies mid
  30 MB stream. Made distinguishable: the arm now emits a loud
  `tracing::warn!(target: "dreamvm_resources::trap", ...)` when it fires, so a
  masked task-death is greppable. (In practice the recv/send tasks resolve their
  own `{error, Reason}` on I/O failure and fill the slot, so the dead arm is the
  panic/abort backstop, not the normal error path -- but a WARN there is free
  insurance for #56.)
- **#56 -- observed (UNCONFIRMED) send/close ordering point.** `bif_close_1`
  (`dreamvm-bif-ssl/src/tls.rs:3406`) removes the socket table entry synchronously
  then traps `WriteHalf::shutdown().await` (close_notify); it does NOT await any
  in-flight bulk `ssl:send` on the shared write half first. IF a `close` ever
  races a mid-`write_all` bulk send, the writer could be torn down mid-record.
  BUT #56's reported symptom is a drop during SUSTAINED send with no explicit
  close, which points at the large-record send/write path (rustls record
  chunking at 768 KiB), NOT this close race -- so this is at most a secondary
  factor. I did NOT audit `tls_socket_send` / the rustls write chunking (out of
  lane). Flagged for the #56 owner.
- **#37 (socket list-mode quadratic in packet size) -- design does NOT
  entrench per-segment charlist assembly.** The shared `trap_io_build` /
  `FramedList` seam carries RAW BYTES across the trap/channel boundary and conses
  the charlist ONCE over the complete buffer at resume (`bytes_to_charlist(&[u8])`
  in `socket_delivery::message_term`, and the recv build closure over the full
  `Vec<u8>`). No per-segment append lives in this seam; any quadratic segment
  reassembly is upstream in the frame/recv layer, so #37 is free to de-quadratic
  it without fighting this design.
- **Perf verdict discipline (steward rule).** This lane makes NO perf claim. The
  socket recv/send hot path is structurally UNCHANGED -- `trap_io` still arms the
  same store-before-wake slot + completion wake it did before; the only delta is
  an identity `build = Ok` wrapper called ONCE at resume (not per byte) and a
  fn-pointer `dead`. If integration wants a no-regression PROOF on the recv rows,
  it must be an `instructions:u` interleaved A/B on `scripts/perf-subsystems.sh`
  socket rows (never wall clock; the box is loaded) -- not asserted here.

## Breakthrough-watch / follow-ups (noted, not chased)

- **The eval-path doc's root-cause narrative should be corrected.** The socket
  wedge it fixed was almost certainly the missing completion wake (parked
  scheduler waited the backstop / boot driver exited early), not a JoinHandle
  latch. The slot+wake fix is right; the "latch" explanation is not reproducible
  in tokio 1.52.3. A future tokio bump could in principle change JoinHandle
  re-poll semantics, but the slot decouples us from that either way.
- **HTTP active-mode charlist deferral** (above) -- the one open class row.
- **Table C `off_heap` cross-boundary escapes** (cross-sched / dying-process /
  cross-node copies) remain a separate seam, out of this lane per the leak doc.
- **`#37` single-build refinement** stays unblocked: the list rows are now
  leak-free, so a batch/single-build consing lever can land without entrenching
  a leak.
