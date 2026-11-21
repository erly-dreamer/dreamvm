# OTP parity gaps and deferrals

This is the authoritative register of every known way DREAM's behaviour differs
from pinned OTP 29.0.5: what diverges, why, and how each live gap is tracked.
The per-module coverage snapshot lives in
[`beam-compat-matrix.md`](beam-compat-matrix.md).

DREAM targets full OTP parity. A deviation is treated as a bug unless it is
documented here as additive, intentional, or out-of-domain. Completed or
rejected findings leave the live register; durable proof belongs in the
compatibility matrix and the relevant crate's current-capability documentation.

OTP pin: **29.0.5**.

> **Four crash-avoidance deviations**, each where OTP crashes rather than answering.
> `socket:ioctl(S, sifflags, _, Flags)` with a flag map OTP cannot encode
> segfaults OTP 29.0.5; DREAM returns the `{error, {invalid, {ioctl_flag, _}}}`
> that OTP's own encoder built and stays up. A hand-assembled `bs_init_writable`
> with a valid OTP-small hint above DREAM's binary limit
> enters OTP's fatal binary allocator; DREAM raises catchable
> `error:system_limit` before allocating. When dynamic atom creation reaches
> the configured `+t` atom-table cap, OTP 29.0.5 aborts the entire emulator via
> `erts_exit(ERTS_DUMP_EXIT, "no more index entries in atom_tab ...")` whereas
> DREAM raises catchable `error:system_limit` in the creating process (fails the
> module load, or drops the peer connection on inbound distribution decode) and
> stays up. When a
> message match specification clears a process's last active trace flag without
> `{message, false}`, OTP 29.0.5 dereferences a freed/NULL tracer ref in
> `trace_send_session` / `trace_receive_session` and crashes with `SIGSEGV`;
> DREAM drops trace emission cleanly and completes the send/receive. These choices favour
> resilience over bug-for-bug replication of an upstream crash. The strongest
> safe evidence for each deviation is named below; the fatal huge-allocation
> case is source-locked rather than executed against OTP. All remain
> reversible pre-1.0. See
> [Intentional deviations](#intentional-deviations) below.

## Taxonomy

Each deviation is classified as one of:

- **ADDRESS**: a real parity gap to close.
- **VERIFY**: expected to work but unproven; proved (or converted to ADDRESS)
  by a differential test against live OTP.
- **FEATURE-FLAG**: a heavy or host-dependent optional that ships
  present-but-off, enabled deliberately.
- **DEFERRED**: a genuine external constraint (an upstream library cannot
  express it, or matching OTP would compromise the safe-Rust posture).
- **OUT-OF-DOMAIN**: a durable ownership boundary (external client libraries,
  arbitrary C-NIF loading, hostile-tenant isolation, C-BEAM internals).

## Parity principle

A deviation is only acceptable when it falls under DEFERRED, OUT-OF-DOMAIN, a
trivial detail no realistic OTP build can observe, or a FEATURE-FLAG opt-in.

**"No consumer yet", "later", or "when a workload needs it" is not a valid
reason to defer parity.** DREAM is a framework/library: it cannot wait for
consumers, and a user who hits a missing OTP feature does not file a bug, they
have a bad experience and quietly leave. Consumer, workload, and measurement
triggers are legitimate for performance work; for parity they are a red flag.
This is enforced structurally: `backlog.md`'s "Triggered work" scope and
`goals-and-non-goals.md`'s "speculative extension points" clause both exclude
parity deferral, citing ADR 0005.

The stock `dreamvm` CLI retains jemalloc and the embedded OTP/Elixir bundle.
The retired `unsafe-jit` and arena mechanisms are not default runtime
authorities. Selected generated execution uses the separate
`execution-word-jit` backend feature; its qualification and default status
belong to the current native execution scope. The curated C backends are
different: ADRs 0026 and
0027 deliberately keep `c-openssl` and `c-pcre2` default-off, and
[ADR 0047](../decisions/0047-cli-c-backend-forwarding.md) forwards them to the
CLI as `c-openssl`, `c-pcre2`, and the aggregate `c-backends`, still default-off.
So the C-only crypto and regular-expression tails are reachable by opt-in rather
than unreachable, while the ordinary build stays pure Rust for both. Enabling
them is not "full parity" and the aggregate feature is deliberately not named
that: the DEFERRED and OUT-OF-DOMAIN rows below are untouched by it.

## Detailed register

Every known live deviation follows, grouped by classification. Follow-on work
flagged inside a row is tracked in `backlog.md`.

### ADDRESS: parity gaps to close

- **Boot does not start the dirty-process signal handlers.** `erl_start`
  (`erl_init.c`) starts `init` first, then `erts_code_purger` and
  `erts_literal_area_collector` at high priority, three
  `erts_dirty_process_signal_handler` processes (normal, high and max priority)
  and `erts_trace_cleaner` at normal priority. DREAM starts the others in that
  order and at those priorities but not the handlers, so every process started
  after the literal-area collector, `erts_trace_cleaner` included, takes the
  pid OTP gives the process started three before it.
  `dream_boot_process_order_diff` compares the order and priorities. Closing
  the gap means starting the handler processes, which also need the
  dirty-scheduler signal requests they serve.

- **Pid numbers follow the scheduler a process runs on.** OTP numbers local
  pids in allocation order, so `init` is `<0.0.0>` and the processes boot
  starts follow it as `<0.1.0>`, `<0.2.0>` and so on. A DREAM pid names the
  scheduler that owns the process and its slot there, and its serial starts at
  1: with one scheduler `init` is `<0.0.1>` and the purger `<0.1.1>`; with
  several, pids placed round-robin spread over the number field (`<0.0.1>`,
  `<0.0.16385>`, ...), and term order follows creation order only while each
  scheduler takes one process in turn. Pid text, `pid_to_list/1` and the term
  order of pids created on different schedulers therefore differ from OTP's.
  Closing the gap means an OTP-shaped pid number and serial that do not encode
  the owning scheduler, which the scheduler routing described in ADR 0014
  relies on.

- **`process_info(Pid, parent)` is always `undefined`.** OTP reports the pid of
  the process that spawned `Pid` (`init` for the processes boot starts); only
  `init` has no parent. DREAM records no spawner. Closing the gap means keeping
  the spawning pid on every local spawn path and reporting it.

- **Boot processes take `user` as their group leader.** On OTP `init` is its
  own group leader and the processes boot starts inherit it. DREAM starts its
  native I/O servers before `init` and gives `init` and the system processes
  `user` as their group leader. Closing the gap means starting boot's
  processes with `init` as their group leader, as `erl_first_process_otp` and
  `erl_system_process_otp` do, and handing `user` to the processes `init`
  starts.

- **`erts_debug:size_shared/1` of a large map.** OTP's `size_shared` counts a
  large map's trie above its `flat_size` (216 against 148 words for 40 integer
  keys); DREAM counts it at `flat_size`. Small maps, and maps reached through
  their values, agree. `dream_erts_debug_surface_diff` keeps its large-map
  terms out of `size_shared`. Closing the gap means reproducing
  `size_shared`'s hashmap arm in `copy.c` against `term_size`.

- **Rustler resource binaries copy their bytes once.** `ResourceArc::make_binary`
  copies the selected bytes when it builds the binary, which keeps the resource
  alive and decodes back to it. OTP's `enif_make_resource_binary` points the
  binary into the resource's memory, so a resource that changes those bytes
  through interior mutability shows the change in an existing binary on OTP but
  not on DREAM. `binary:referenced_byte_size/1` and the virtual binary heap
  already use the resource's OTP allocation size on both.

- **References decoded with a third id print DREAM's own parts.** A reference
  that arrives through `binary_to_term/1` or distribution keeps its three wire
  ids, but `ref_to_list/1` and `erts_internal:term_to_string/1,2` print the
  28-, 18- and 18-bit parts of DREAM's local reference word and ignore the third
  id. OTP prints the wire ids, so `#Ref<0.3.2.1>` on OTP reads
  `#Ref<0.0.32768.1>` on DREAM. References DREAM creates round-trip through
  `list_to_ref/1` either way.

- **Retrying an autoloaded module whose `on_load` failed.** When a module that a
  call or `code:ensure_loaded/1` needed fails its `on_load`, every waiting call
  answers once (`{error, on_load_failure}` from `ensure_loaded`), but later calls
  do not load the module again until another image of it is loaded explicitly or
  the code path changes. OTP's `code_server` reads the file and runs `on_load`
  again on each request, so a later attempt can succeed.

- **Reloading the current bytes of a module with `on_load`.** When
  `code:load_binary/3` loads the bytes that are already current, and those
  bytes have an `on_load` function, it answers `{module, Mod}` but does not run
  `on_load` again. OTP installs a new instance and runs `on_load` on every load.
  `erlang:finish_loading/1` treats an `on_load` image whose bytes match the
  current generation as a re-run of its own call and does not install it.
  Closing the gap means identifying a re-run by its pending answer rather than
  by the image's content. `dream_code_load_caller_mail_diff` loads distinct
  outcomes and leaves out this reload.

- **Break menu `(i)nfo` sections.** `break.c::info` prints `erts_memory`,
  then hash- and index-table statistics for the atom, module and export
  tables, the register, fun, node and distribution tables, and the
  allocator areas. DREAM prints the `=memory` block (the same values as
  `erlang:memory/0`) and the atom and module tables' `limit` and `entries`;
  the hash-table statistics, index `size`, and the remaining tables and
  allocator sections need readers the VM does not expose.

- **`os:set_signal/2` error_info cause.** An invalid option raises `badarg`,
  but the error_info lacks OTP's `cause => badopt`
  (`erl_bif_os.c::os_set_signal_2`), so `erl_kernel_errors` explains the
  signal argument instead of the option. Native-BIF exception lowering in
  `dreamvm-core-exec` drops the cause; the BIF already raises it.

- **Unbound processes on an offline scheduler.** When
  `erlang:system_flag(schedulers_online, N)` takes a scheduler offline, its
  unbound processes keep running there, where OTP migrates them to an online
  scheduler, so their `erlang:system_info(scheduler_id)` can name an offline
  scheduler. Bound processes wait for their scheduler as on OTP, and
  `process_flag(scheduler, N)` moves a BEAM caller as OTP does. A Rust process
  that runs the call through BEAM code records the binding but stays on the
  scheduler its native side is attached to.

- **A map built with literal keys holds its own keys tuple.** OTP's loader
  turns a small map built from literal keys into `i_new_small_map_lit`, which
  shares the module's literal keys tuple (`new_small_map_lit` in
  `beam/jit/x86/ops.tab`). DREAM builds a keys tuple on the heap for each such
  map, so the map takes `1 + Keys` more heap words: 40 `#{a => I, b => I}` maps
  report `recent_size` 400 after a full sweep where OTP reports 280. Pinned by
  `dream_gc_heap_object_sizes_diff`.

- **An off-heap binary reached only through a sub-binary counts eight words.**
  OTP's off-heap binary data is a three-word `BinRef` on the heap, and each
  bitstring term over it is a five-word `ErlSubBits` (`erl_bits.h`), so a
  sub-binary of a binary no other term holds takes eight words. DREAM's
  off-heap binary object is both the `BinRef` and its own term, and a collection
  counts it at `ERL_REFC_BITS_SIZE` 8 even when only a sub-binary refers to it:
  40 150-byte parts of 200-byte binaries report `recent_size` 600 after a full
  sweep where OTP reports 400. Pinned by `dream_gc_heap_object_sizes_diff`.

- **Small bitstrings take three more heap words.** OTP keeps a bitstring of
  at most 64 bytes on the heap as one heap-bits object, a header and a size
  word before its data (`heap_bits_size`, `erl_bits.h`). DREAM's heap binary
  holds whole bytes only, so a bitstring whose length is not a multiple of 8
  is a four-word sub-binary over a heap binary of its own bytes: three words
  more than OTP's in `heap_size`, `total_heap_size`, `memory` and the
  collections they decide. The sub-binary refers only to that exact binary,
  so it keeps nothing larger alive: every region taken from a binary, whether
  by matching, `binary_part/3`, `split_binary/2` or `list_to_bitstring/1`, is
  extracted as OTP's `erts_build_sub_bitstring` extracts it, and
  `binary:referenced_byte_size/1` agrees. Whole-byte binaries have OTP's
  size. When a test needs OTP's size here, the route is the OTP-size accounting
  on `RegionOwner`, made signed so that a term DREAM stores larger reports OTP's
  smaller size, as references report their larger one. A heap binary that
  carries a bit length would change every binary BIF, the `bs_*` instructions
  and the JIT, and needs its own design.

- **Signal handling reductions.** As in OTP, the non-message signals a process
  handled since it last ran cost it `cnt / 4 + 1` reductions of its next slice,
  counted per signal as `erts_proc_sig_handle_incoming` counts them
  (`erl_proc_sig_queue.c`), and a process that does not run after them is still
  charged them (`erts_schedule`, `erl_process.c`). DREAM handles every pending
  signal at once, where OTP stops near `ERTS_SIG_HANDLE_REDS_MAX_PREFERED`
  reductions and handles the rest in later slices, and it charges nothing for
  the `check_process_code` system task that OTP runs in the same scheduling.

- **Collections at schedule-in and after BIF calls.** As in OTP, a
  collection bills its process `gc_cost` (`erl_gc.c`) out of the running
  slice, at most what is left of it; a collection another process requests
  bills the next slice the same way, and the copy of a released literal area
  bills it past its end (`dream_gc_reductions_diff`). OTP also collects any
  process it schedules in whose heap fragments or binaries call for it
  (`ERTS_IS_GC_DESIRED` in `erts_schedule`, `erl_process.c`). DREAM does so
  only before a call that returns through `erlang:bif_return_trap/2`
  (`ERTS_BIF_YIELD_RETURN`), because its heap fragments also hold the unread
  messages that OTP's test leaves out. Its other collections happen at the
  process's next heap test or receive, so their cost lands later in that
  slice. A requested collection or literal copy runs at once while a call
  that OTP runs with collection off (`erts_set_gc_state`) is parked, where
  OTP defers it until the call returns. A hibernated process that copies
  literals is not compacted again or billed for it. Before saving a raise's
  trace, DREAM collects when heap fragments outgrow the free heap; OTP checks
  that after every BIF call (`ERTS_IS_GC_AFTER_BIF_DESIRED`), where DREAM
  checks only after one whose result spilled, and not before a raise by an
  instruction.

- **`max_heap_size` accounting and kill points.** The settings, the `killed`
  exit, the logged report's shape, and the collection-time checks follow
  `erl_gc.c` (`dream_max_heap_size_flag_diff`). A breach with `kill => false`
  logs nothing, where OTP logs at each collection over the limit, and the
  report's stacktrace is empty. The rows of `dream_max_heap_size_policy_diff`
  and `dream_gc_trace_info_diff`'s raw counters still differ for these causes:

  | Rows | Exact cause |
  | --- | --- |
  | Heap-block objects at OTP's size | Some DREAM objects are smaller than OTP's: a reference is 2 words to `ERTS_REF_THING_SIZE` 3, an external pid or port 2 to 4, an external reference 2 to 4 where OTP's takes 4 to 6, an off-heap binary 2 to `ERL_REFC_BITS_SIZE` 8. A collection counts what it keeps and what it promotes at OTP's size, and every delivered message copy charges OTP's surplus, so `heap_size`, `recent_size`, `old_heap_size` and the young usage that sizes the next heap block and a first old heap count them as OTP does (`dream_gc_heap_object_sizes_diff`). An object a process builds on its heap block after a collection counts at DREAM's size until the next collection. The heap test that decides when a process collects sees the block's physical room, which such objects and an on-heap message copy's surplus leave larger than OTP's, so the process collects later than OTP and keeps a different split of live data and garbage: an `erl_eval` receiver of ten references reports `heap_size` 196 where OTP reports 199. A full sweep sizes its block from the usage it saw, so it can pick a different size than OTP's. |
  | `rebuilt_integer_boxing_identity_matches_otp`, `sequence_boxing_boundaries_match_otp` (`otp_edge`) | DREAM's small integers are 61-bit; OTP's are 60-bit (`MAX_SMALL` is 2^59 - 1). 2^59 through 2^60 - 1 stay immediate, so a rebuilt one is identical and a sequence of them allocates no bignums and is not killed. |
  | Off-heap queue messages a collection kept | OTP keeps an off-heap queue's unread messages in their own heap fragments, outside `heap_size` and `mbuf_size` (`erts_process_gc_info`). DREAM does until a collection, which moves them into the heap block, where `heap_size` counts them. |
  | `shared_map_siblings_keep_magic_backing_across_literal_release`, `shared_map_versions_and_unread_literal_obey_gc_and_heap_limits` | When a `persistent_term` binding is replaced or erased, OTP queues its literal area for release (`erts_queue_release_literals`) and the literal area collector makes each holder copy the area's terms onto its heap (`erts_copy_literals_gc`, beam_bif_load.c); these rows' shared map copies do not yet match OTP's. |
  | Off-heap queue refc binaries | DREAM charges a refc binary in an off-heap queue's message when it is delivered. OTP charges it when the message is received (`erts_save_message_in_proc` adds the fragment's `overhead`). |

- **Same-pid apply with more than 255 arguments.** A Rust home's `apply` or
  `apply_caught` resolves like `erlang:apply/3` and raises `undef` for 256 to
  1022 arguments and `system_limit` beyond, as `beam_common.c::apply` does. OTP
  reaches that `undef` through `error_handler:undefined_function/3`, so it
  first autoloads the module and an uncaught one carries `[{M, F, Args, []}]`;
  DREAM raises the bare reason without loading the module.

- **`setnode/2` without a transport.** OTP's `setnode/2` names a node that has
  a registered `net_kernel` but is not yet alive, with no listener behind it
  (the state `net_kernel:start_protos_no_listen/4` uses). DREAM's distribution
  owner always brings a transport with the name, so that one state raises
  `notsup`; every other call answers OTP's `badarg`.

- **`busy_dist_port` names the node.** A sender that suspends on a busy
  distribution connection reports `{monitor, Pid, busy_dist_port, Node}` where
  OTP names the connection's controller port, because DREAM's connections are
  native and have no port. How often the event fires depends on when the
  connection drains, as in OTP.

- **Sequential trace tokens on system messages queued before any token.** A
  `'DOWN'`, timer or port message leaves the receiver's token as it is, as
  OTP's `am_undefined` does, once any process in the VM has held a token. One
  queued before that, and received after its receiver has set a token, resets
  the token, where OTP keeps it: DREAM marks system messages only once
  `seq_trace` is in use, so that untraced work pays nothing
  (`dream_seq_trace_send_reset_diff`).

- **Emulator reports without a logger.** When no logger process is running,
  DREAM drops emulator reports such as `Too many processes`, where OTP prints
  `(no logger present) unexpected logger message` to stderr.

`cargo xtask bif-gap-sweep` lists the `erlang` functions that pinned OTP has and
`dreamvm` lacks. Each raises `error:undefined` from the `erlang.beam` stub where
OTP returns a value or `badarg`. A differential test against pinned OTP closes
each row; where one already exists it is named.

- **`erlang:memory/0,1` counts.** The items, their order, how they sum, and
  the `memory/1` errors match OTP. `processes` is process heaps, queues, and
  the process table, and `processes_used` leaves out the table's vacant slots.
  `atom` and `atom_used` are the atom table's index structures plus its
  reserved and used name space. `system` is atom, binary, code, and ETS memory
  only: VM memory outside those categories, which OTP's `system` includes, is
  not counted. The category counters are shared by every VM in one OS
  process, so an embedder running several VMs sees their sum. An improper
  list argument raises `badarg` where OTP's `erlang.erl` raises
  `function_clause` from `memory_1/2`.

| Functions | State needed | Existing differential |
|---|---|---|
| `term_to_iovec/1,2` segmentation | OTP also returns a binary of 64 bytes or more, when byte-aligned, as its own segment that shares the source's backing; DREAM returns one segment holding the whole encoding. The concatenation is identical. The scattered `local` hash differs from the flat one in OTP only | `dream_local_ext_diff` (its segment-size rows) |
| Match-spec `get_tcw` and `set_tcw` | reading and setting the trace control word from a trace match spec; `system_flag(trace_control_word, N)` and `system_info(trace_control_word)` keep the word | `dream_error_info_rest_diff` |
| `match_spec_test/3` | the ETS and trace match-spec linter with OTP's warning and error text, and the trace-spec runner | `dream_ets_match_spec_nesting_diff` |

`list_to_port/1` and `list_to_ref/1` accept the strings that `port_to_list/1`
and `ref_to_list/1` print for this node: channel `0`, a port number below
`2^32`, and the reference parts `ref_to_list/1` prints (28, 18 and 18 bits). OTP also accepts larger numbers
and other channels' external identifiers.

The sweep also lists missing `erts_internal` exports that no OTP module
imports. They are emulator plumbing, not part of the standard surface, and the
sweep does not count them.

These observability and process-control behaviors are still missing. The rest
of each surface matches pinned OTP:

| Behavior | What is missing | Differential |
|---|---|---|
| Call profiles and meta traces | `eprof` reads back only the modules `code:all_loaded/0` lists, which omits modules DREAM loaded outside the code server. `call_memory` charges the words OTP's process dictionary allocates (its `{Key, Value}` tuples, bucket lists and rehashing) by following OTP's table layout, but an atom created at run time has another atom-table index than on OTP, so when such an atom is a key, or part of one, its bucket and the words a `put/2` or `erase/1` charges can differ. Appending twice to one kept prefix that does not end on a byte boundary, as in `P = <<X/binary, 1:3>>, A = <<P/bitstring, 1:1>>, B = <<P/bitstring, 1:1>>`, charges `call_memory` 5 words for `B` where OTP charges 8: OTP cleared `P`'s writable flag when it built `A`, and DREAM keeps no record of that. A message's words count when it reaches the mailbox, not at the `receive` that takes it, so `call_memory` charges them to the function the process was in then. Tracer modules (`{tracer, Module, State}`, `{meta, Module, State}` and a `{Module, State}` session tracer) run their `enabled` and `trace` callbacks as on OTP. `trace_info(MFA, call_time | call_memory)` lists processes in the order they were first charged, not in OTP's hash order. A dropped session handle is not destroyed by garbage collection. Function patterns, `meta` traces, and the `call_count`, `call_time` and `call_memory` breakpoints of each session, with their `trace_info/2` and `trace:info/3` readback, match OTP, as do `trace_pattern(on_load, ...)` requests, which arm each module that becomes current later. | `dream_trace_pattern_profile_diff`, `dream_profiler_trace_diff`, `dream_trace_meta_diff`, `dream_intercept_profile_charge_diff`, `dream_trace_pattern_on_load_diff` |
| Order of `garbage_collection` trace events | A turn's GC events reach the tracer before the turn's other trace events, so a tracer that also gets `send`, `'receive'`, or `call` events from the process can see a GC event ahead of an event OTP reports first. | `dream_gc_trace_info_diff` |
| `system_profile/2` with `runnable_ports` or `exclusive` | A signal a process runs on an open port reports its edges as OTP does. Port work the host runs on its own, such as output from a spawned program or a queued write, reports none, where OTP reports the port's run-queue edges. A port profiler receives no events. Under `exclusive`, the caller's `Where` names the function making the call, where OTP names the process's `current` pointer, which inside a BIF can be an internal function such as `erlang:bif_handle_signals_return/2`; around `Port ! Msg`, DREAM's `Where` is 0. | `dream_trace_observability_diff` |
| Port tracing edge cases | A port keeps the entry of a tracer that has exited. OTP drops that entry at the port's next event of a flag the entry traces, so a later `trace(Port, true, Flags)` by another tracer leaves only `Flags`; DREAM keeps the union with the old flags. A port's events for a call wait for the end of the caller's turn when the caller already sent its tracer a signal earlier in that turn, and data the port reads back meanwhile can reach the tracer first. Two ports that trace each other differ too: OTP writes each trace frame to the other port as a command it traces in turn, and the pair livelocks, while DREAM does not trace a tracer port's own frame write. | `dream_port_trace_lifecycle_diff` |
| `system_monitor` `long_schedule` | Ports never report a long schedule: DREAM runs a port's work inside the calling process's turn or on the host, never as a timed port task (`monitor_long_schedule_port`, erl_trace.c). A process's first long turn reports `in` as `undefined` when the process waits in a `receive` at the entry of the function it was spawned in, because DREAM charges no reductions for reaching it and so cannot tell it from a process that has not run yet. | `dream_system_monitor_events_diff` (processes) |
| `save_calls` call history | `process_flag(save_calls, N)` and `process_info(Pid, last_calls)` switch, answer and fail as on OTP, but no call is recorded: `last_calls` is `[]` while the flag is on, where OTP lists the saved `{M, F, A}`, `send`, `'receive'` and `timeout` entries (`save_calls`, erl_trace.c). | `dream_save_calls_diff` |
| Time warp modes and time offset monitors | Whatever clock policy `+C` selects, `system_info(time_warp_mode)` answers `no_time_warp` and `system_flag(time_offset, finalize)` answers `final`, where OTP 29 answers `multi_time_warp` and `volatile` by default and `single_time_warp` and `preliminary` under `+C single_time_warp`. A time offset monitor never receives `{'CHANGE', Ref, time_offset, clock_service, Offset}`, so finalizing a single time warp delivers nothing. The monitors are not recorded on the process either: `process_info(Pid, monitors)` omits `{time_offset, clock_service}` and `demonitor(Ref, [info])` answers `false`. | `dream_time_offset_monitor_diff` (`no_time_warp`) |
| `process_display/2` output | It prints DREAM's own frames: instruction-index addresses, `y` registers, and compound terms shown by shape. OTP leaves the format unspecified. | `dream_process_suspend_resume_diff` (return values) |

### VERIFY: behavior still to prove

No open rows.

### FEATURE-FLAG: explicit optional capabilities

The C backends are default-off in both their leaf crates and the stock CLI,
exactly as ADRs 0026 and 0027 specify. Explicit feature builds are maintained,
but they do not make the default executable parity-complete. wx is a separate
host-capability gate.

| Item | Where | Shape |
|---|---|---|
| `re` PCRE2-only constructs (`\X` graphemes, `(?R)`/subroutines, `(?(DEFINE))`, CR/`\R` newline modes) | `dreamvm-bif-erlang` `re_pcre2.rs`; `c-pcre2`; ADR 0027 | The safe default is differential-locked for the subset it accepts. Explicit `c-pcre2` builds cover the PCRE2 tail; the optional harness has one environment-dependent compile-test defect, while its runtime assertions pass. Stock CLI builds do not enable it. |
| Importing a valid serialized regex recompiles its edited fallback fields | `dreamvm-bif-erlang` selected regex import | Given the same OTP-exported version-1 pattern bytes, OTP runs the serialized program even if its original-source or original-options tuple fields are edited. DREAM recompiles those fallback fields, so changing a caseless `abc` export to source `xyz` or options `[]` changes a match for `AbC` into `nomatch`; OTP still matches. The unedited export matches on both engines. Header and CRC validation does not establish serialized-program equivalence. OTP `erl_bif_re.c::re_import_1` uses the decoded program when decoding succeeds and consults source/options only after an unsupported-format result. The optional PCRE2 backend owns a safe `pcre2::bytes::Regex`, whose current API exposes neither deserialization nor adoption of decoded code. Raw decoding cannot populate its private code owner, so exact imported-program execution needs a safe owned-code API and a separate safety and ownership decision in the [regex scope](../crates/dreamvm-bif-erlang.md#regular-expressions). Portable unknown-version exports use OTP's fallback contract and do not close this obligation. |
| c-openssl exotic crypto (Ed448, brainpool/binary curves, DSS, SRP, RSA-X9.31) | `dreamvm-bif-crypto`; ADR 0026 | The optional suite passes under `c-openssl`; stock CLI builds do not enable it. X448 has moved to the safe default. Ed448 remains optional until a stable mature Rust backend exists. |
| **wx** (+ `observer`/`debugger`/`et`/`reltool` GUI frontends riding it) | `backlog.md` | See below. The GUI frontends ride the wx flag; the backends (`observer_backend`, `et_collector`, `reltool_server`) already auto-load and work. |
| Native code coverage (`code:set_coverage_mode/1`, `get_coverage/2`, `reset_coverage/1`, `get_coverage_mode/0,1`) | `dreamvm-bif-erlang` `core_bifs.rs`; `dream_code_coverage_diff` | OTP's capability predicate is `code:coverage_support/0`, true only in a `BEAMASM` build (`erts/emulator/beam/erl_bif_coverage.c`). DREAM answers `false` and raises `badarg` from every other coverage function, which is what OTP's `code.erl` documents for a runtime without coverage; the `cover` module then uses its own instrumentation and matches pinned OTP live. The native `function`, `function_counters`, `line` and `line_counters` modes are a planned capability tracked by the ignored differential. |

#### Packaging direction

ADRs 0026 and 0027 intentionally chose additive default-off C features, and
[ADR 0047](../decisions/0047-cli-c-backend-forwarding.md) now forwards them to
the shipped executable as `c-openssl`, `c-pcre2`, and the aggregate
`c-backends`. All three stay off by default, so nothing about the default
posture changed: `--no-default-features` remains the leanest build, and
ordinary defaults are still pure Rust for both capability tails.

The tails are therefore reachable by opt-in rather than unreachable. They are
still not *on* out of the box, and the aggregate feature is deliberately not
called "full parity" — enabling it leaves SLH-DSA, wx, and every other DEFERRED
and OUT-OF-DOMAIN row below untouched. ADR 0047 makes no static-packaging or
prebuilt-binary promise; an embedder enables the same features on its own
dependency edge.

#### wx detail

The real cost is large, and this is not "flip the bundled `.beam` on":

- wx is a C-NIF app (`wxe_nif.c`, `ERL_NIF_INIT`/`enif_*`), so it rides the
  general C-NIF ABI that ADR 0025 makes a permanent non-goal. `load_nif`
  returns `{error,{load,not_supported}}`, so the wx `.beam` are dead without
  the NIF and every GUI frontend raises.
- The binding is ~236 generated `.erl` modules plus ~95k lines of generated C++
  glue over the wxWidgets class tree.
- A real opt-in needs either a narrow ADR exception to 0025 for a native `wxe`
  port bridging wxWidgets (the ADR-0021 "necessary FFI" precedent), or a
  curated Rust GUI backend mirroring the `wxe` surface, plus wxWidgets and a
  display server at runtime. (This dev host is headless: no `wx-config`, no
  `libwx`, empty `DISPLAY`; the flag ships off here.)

The current disposition is a FEATURE-FLAG opt-in behind a dedicated ADR plus
native `wxe` design, not a packaging toggle. For a typical headless server/library
project it is not a "just works" blocker (many teams use `observer_cli`, a
pure-Erlang TUI that would auto-load, worth verifying as the batteries-included
observability answer).

### DEFERRED: genuine external constraints

| Item | Where | Reason (verified) |
|---|---|---|
| SLH-DSA | `dreamvm-bif-crypto` | A crate exists, but no mature, audited stable safe-Rust backend currently meets DREAM's security-primitive bar. Re-evaluate on backend maturity, not merely publication. |
| Argon2 direct-MFA raw versions other than 16/19 | `dreamvm-bif-password` | The reference C NIF accepts any `u32` version; RustCrypto Argon2 models versions 16 and 19. DREAM is exact for those and the package wrapper normalizes to 19. |
| Exact numeric value of large-map `erts_internal:map_next/3` paths | `dreamvm-bif-maps`, `dreamvm-term` | Large-map paths decode packed child indices against DREAM's canonical routing-hash trie. Negative Small paths use their unsigned immediate payload; negative boxed paths raise `badarg`. The map owner supplies bounded hashing, ordering and path selection under the original retained roots. OTP's private hash bits and raw numeric path sequence are not portable between VM implementations. Public `maps` iterators round-trip their own paths; hand-authored paths can select different associations or fail against different trie geometry. See the [map scope](../crates/dreamvm-bif-maps.md#resident-map-boundary) for supported behavior. |
| Backward (N-1) OTP stdlib selection | `backlog.md` | Post-1.0, and about running against older OTP, not a current-pinned-parity gap. |

### OUT-OF-DOMAIN: durable boundaries

Not parity gaps, but durable ownership boundaries:

- `erl_interface` / `jinterface`: C/Java client libs for external programs,
  never loaded in-VM.
- `erl_ddll`: arbitrary `.so` loading (safe-Rust posture, ADR 0025).
  `try_load/3` of a shared object that exists answers
  `{error, no_ddll_available}` where OTP loads it; every answer for the static
  drivers and for missing files matches OTP (`dream_erl_ddll_static_drivers_diff`).
  `runtime_tools`' `trace_ip_drv` is linked in rather than loaded, so `dbg`'s
  failed load is ignored and the driver opens anyway.
- General C-NIF ABI: ADR 0025 non-goal (the reason wx needs a dedicated
  exception).
- Hostile-tenant isolation: needs an OS/process boundary.
- Erlang-driven distribution carriers: DREAM terminates distribution
  connections in Rust, so no Erlang process is ever a dist controller and no
  dist handle resolves. A custom `-proto_dist` module whose controller calls
  `erlang:dist_ctrl_get_data/1` and its siblings cannot run. The functions
  exist and raise the exceptions OTP raises for a handle that does not resolve
  (`dist.c`): `notsup` from `dist_ctrl_input_handler/2`, `dist_ctrl_get_data/1`,
  `dist_ctrl_get_data_notification/1`, `dist_ctrl_get_opt/2` and
  `dist_ctrl_set_opt/3`; `badarg` from `dist_ctrl_put_data/2` and
  `dist_get_stat/1`. `erts_internal:new_connection/1` and
  `abort_pending_connection/2` keep OTP's pending-entry state per VM, so a
  handle they return resolves in those calls, and
  `erts_internal:create_dist_channel/3` returns `badarg` as OTP does when no
  true `net_kernel` runs. `crates/dreamvm-cli/tests/dream_dist_bif_diff.rs`
  compares all of it with the pinned OTP.
- SCTP through the classic inet driver: DREAM links in `tcp_inet` and
  `udp_inet` but not `sctp_inet`, so `gen_sctp:open/0,1,2` answers
  `{error, eprotonosupport}` and `open_port({spawn_driver, "sctp_inet"}, _)`
  raises `badarg`. That is what OTP does on a host whose kernel lacks SCTP; on
  a host with SCTP, OTP opens the socket.
- C-BEAM internal observability: run-queue edges of port work the host runs
  on its own, lock counting, DTrace/SystemTap (ADR 0016).
- Ephemeral mid-turn GC status: OTP's `process_info(Pid, status)` can observe
  `garbage_collecting` concurrently while `ERTS_PSFLG_GC` is active. In DREAM,
  garbage collection executes synchronously within a single scheduler turn
  while holding exclusive resident slot access, so concurrent callers do not
  observe a mid-collection `garbage_collecting` window unless GC yields across
  turns.
- Cross-scheduler `process_info` signal round-trip latency: DREAM gives each
  scheduler private process records without shared cross-scheduler process-table
  locks (`observability-o4-introspection.md`), so `process_info(P, K)` for a
  process homed on a sibling scheduler uses a request/reply signal round trip
  (~7 us at `+S 8`) rather than OTP's `erts_try_lock_sig_free_proc` in-place
  read. Same-slot requester wakeup is locked by
  `dreamvm-sched/tests/cross_sched_process_info_resume.rs`.
- Undefined map and ETS iteration order, including the exact sequence of a
  valid `digraph_utils:topsort/1` result. Within one map, `maps:keys/1` and
  `maps:values/1` preserve the association order of `maps:to_list/1` and the
  default iterator, including after updates that share a literal key tuple.
  The `sofs:family_to_digraph/2`
  documentation example reaches that boundary; its original failed verdict
  remains recorded. See the [upstream footgun](../process/upstream-footguns.md#graph-traversal-order).

<a id="intentional-deviations"></a>

### Intentional deviations: DREAM diverges deliberately

- **`erts_debug` emulator probes.** `erts_debug:instructions/0` answers `[]`:
  DREAM's interpreter runs none of OTP's specific instructions, whose names
  OTP lists. DREAM has no dirty schedulers, so the dirty-scheduler test BIFs
  `dirty_cpu/2`, `dirty_io/2`, `dirty/3` on a dirty type, and `dirty/3`'s
  `copy`, `send`, `wait`, `reschedule` and exit-probe operations raise
  `notsup`; `dirty(normal, scheduler, type)` and `dirty(normal, error, E)`
  answer as OTP does. `erts_internal:term_type/1` reports a small
  `erts_debug:unaligned_bitstring/2` result as `heap_binary`, the type every
  other small bitstring has in OTP, where OTP reports `sub_binary`. Pinned by
  `dream_erts_debug_surface_diff`.

- **Scheduler and allocator flags without the machinery.**
  `erlang:system_flag(multi_scheduling, _)` records blocks, returns, and
  releases them on exit as OTP does, and `system_info` reports them, but the
  other schedulers keep running. A process runs on the scheduler its pid
  names, so DREAM cannot move the blocker to scheduler 1. A change to
  `schedulers_online` or `dirty_cpu_schedulers_online` reads back at once
  where OTP applies it asynchronously. `scheduler_bind_type` accepts OTP's
  orders and reports the one set, but schedulers do not bind to CPUs.
  `erts_alloc` answers `notsup` for every OTP allocator, OTP's answer for a
  disabled one, because DREAM runs none of them; OTP can answer `ok` for an
  enabled allocator's `sbct`.

- **Microstate accounting measures three states on scheduler threads.**
  `erlang:system_flag(microstate_accounting, true | false | reset)` returns
  what OTP returns, and `erlang:statistics(microstate_accounting)` returns one
  map per thread with OTP's seven states, in nanoseconds. DREAM times
  `emulator` (a process turn, less its garbage collections), `gc`, and `sleep`
  (a scheduler parked waiting for work). It does not track `aux`, `check_io`,
  `other`, or `port`, which always report 0, so time between turns is not
  counted. Only `scheduler` threads are listed: DREAM runs no separate poll,
  aux, async, or dirty scheduler threads to account for.

- **OS signals in an embedded VM.** One VM per OS process owns the signal
  dispositions. In a VM that does not own them, `os:set_signal/2` answers
  `ok`, as OTP does for any valid signal on Unix, but changes nothing: that
  VM's `erl_signal_server` never receives signals. The CLI's VM always owns
  them; an embedded VM opts in through its configuration.
- **`ignore` is a caught, dropped signal.** OTP installs `SIG_IGN`. DREAM
  catches the signal and drops it, so programs started afterwards do not
  inherit the ignore, and `sigchld` set to `ignore` (OTP's boot setting) does
  not make the kernel reap children, which DREAM's port and child-process
  waits rely on. BEAM code observes the same thing in both runtimes: the
  signal has no effect.
- **SIGTERM during boot.** OTP drops a SIGTERM that arrives before
  `erl_signal_server` is registered. DREAM's boot is slower, so until its
  configured applications run and `init` reports `started` it exits 0 on such
  a SIGTERM instead.

BEAM-compat is the rule; these are the consciously-chosen exceptions where DREAM
does not match OTP because OTP's behaviour is a bug, not intended semantics.
Each deviation is documented in code and carries the strongest safe executable
or source evidence available for its shape. Reportable upstream defects are
tracked in `upstream-issues.md`. Recorded here rather than decided silently:
they touch the BEAM-compat non-negotiable. None of them changes a result OTP
actually returns.

- Term copying preserves internal sharing. OTP's `copy_struct` unfolds a
  shared graph into a tree, so a term crossing into another process, an ETS
  table, or off-heap storage costs its TREE size; DREAM's copy memoises by
  source word past a small threshold, so a graph reachable by several paths is
  copied once and stays shared. The result is structurally identical — same
  equality, same ordering, same `flat_size` — and strictly smaller in memory.
  Not a stylistic choice: without it, `maps:put/3` into a large map re-expanded
  a shared value on every insert, and compiling one `gleam_stdlib` module under
  the `inline` compile option passed 56 GB RSS where C BEAM takes 0.23 s.
  Measured on a 22-deep shared DAG sent between processes: C BEAM 95 ms and
  100 MB, DREAM 140 ms and no measurable growth. OTP specifies no sharing
  behaviour for copies and ships `erts_debug:size_shared/1` and `copy_shared/1`
  precisely because the unfolding is an artifact rather than a contract, so
  nothing a pure-BEAM program can observe changes — only the footprint,
  downward. The threshold keeps small copies, which is nearly every message
  send, on exactly the path they were on before. Pinned by
  `dream_inline_copy_blowup_diff`.

- `socket:ioctl(S, sifflags, Name, Flags)` with a flag map OTP cannot encode.
  `prim_socket:ioctl/4` forwards `enc_ioctl_flags/1`'s own
  `{error, {invalid, {ioctl_flag, _}}}` to the NIF as if it were the flag map,
  and OTP 29.0.5 segfaults on both an unknown flag name and a non-boolean flag
  value. DREAM returns that error and stays up. There is no oracle to diff
  against, so
  `dream_socket_modern_ops_diff::dream_rejects_unencodable_sifflags_where_otp_crashes`
  pins DREAM's own answer; recorded in `upstream-issues.md`.

- A valid OTP-small `bs_init_writable` hint above DREAM's binary limit. OTP
  29.0.5 passes the value directly to `erts_bin_nrml_alloc`, whose rejection
  invokes `erts_alloc_enomem` instead of raising a BEAM exception. DREAM checks
  its 2^45-byte writable-binary limit first and raises catchable
  `error:system_limit` with the opcode's top frame, leaving X0 and the
  instruction pointer unchanged until exception installation commits. The
  real differential deliberately uses bounded hints because asking OTP to
  allocate tens of terabytes risks killing the child or host. The selected
  writable source guard pins the capacity classification and exception-only
  allocation retry; `dream_binary_append_growth_diff` pins bounded hint and
  OTP-small fallback behavior on both engines.

- A `SPAWN_REQUEST` whose argument list is not a proper list. OTP accepts the
  frame, sends the spawn reply, and the child then exits `badarg` from
  `erlang:apply(M, F, Args)` in `erts_internal:dist_spawn_init/1`. DREAM closes
  the carrying connection as a bad frame instead. The scheduler's inbound
  spawn path builds exactly one argument per list element, so carrying a
  non-list needs a new spawn shape in `dreamvm-resources` and `dreamvm-sched`
  for a frame no released VM emits. A conforming peer is unaffected; an
  argument-count versus MFA-arity mismatch is not a deviation, because OTP
  ignores the arity field and DREAM does too.

- Atom-table cap exhaustion raises catchable `error:system_limit` rather than
  aborting the emulator. Both VMs hold the same number of atoms: the `+t` value
  rounded up to whole 1024-entry index pages (`+t 20000` holds 20 480). Creating
  one more makes pinned OTP 29.0.5 terminate the entire emulator via `erts_exit`
  (`erts/emulator/beam/index.c::index_put_entry`), writing a crash dump and
  killing every process on the node. DREAM's `AtomTable::try_intern`
  (`dreamvm-core-word`) refuses the atom instead, and its callers report the
  failure where it arose: `list_to_atom/1`, `binary_to_atom/1,2`, and
  `binary_to_term/1,2` raise `error:system_limit` in the creating process;
  `erlang:prepare_loading/2` and `code:load_binary/3` return
  `{error, system_limit}` and a failed autoload surfaces as `undef`; an inbound
  distribution frame that needs a new atom takes its connection down as a bad
  frame. The VM and all sibling processes keep running, and existing atoms keep
  resolving. This choice reflects DREAM's resilience posture
  (`docs/stewardship/resilience.md`) and the embedded model, where aborting the
  OS process would tear down unrelated host services. Atoms made by native code
  through the Rustler bridge (`Atom::from_str` and friends, OTP's
  `enif_make_atom`) raise `system_limit` the same way. Atoms the VM itself
  names bypass the cap, as OTP creates its equivalents at boot. The
  differential `crates/dreamvm-cli/tests/dream_atom_limit_diff.rs` proves the
  shared capacity, OTP's abort, and DREAM's surviving behaviour.

- `dreamvm_net_kernel` answers unhandled `gen_server` calls with `{error, unsupported}`
  immediately instead of timing out. OTP's `net_kernel` handles its known request
  tuples and answers everything else with `{noreply, State}`
  (`lib/kernel/src/net_kernel.erl:1341-1342`), so a caller using
  `gen_server:call(net_kernel, UnknownReq)` blocks until its call timeout
  (default 5000 ms) and exits `{timeout, {gen_server, call, ...}}`. DREAM's
  `dreamvm_net_kernel` surrogate answers unhandled calls with
  `{reply, {error, unsupported}, State}` from its `handle_call/3` clause for
  unknown requests (`crates/dreamvm/sources/dreamvm_net_kernel.erl`)
  immediately, failing fast on unsupported distribution control requests rather
  than freezing the caller for 5 seconds. Exercised in
  `crates/dreamvm-cli/tests/dream_remsh_target_pty.rs:250`.

- Blocking-pool / dirty-NIF admission saturation raises catchable
  `error:system_limit` rather than queuing unboundedly. When in-flight tasks on
  `BlockingPool` (`crates/dreamvm-resources/src/blocking_pool.rs:43-54`, used for
  `DirtyCpu`/`DirtyIo` Rustler NIFs and blocking BIF offloads) reach
  `pool_size + 64`, DREAM rejects new admissions and raises a catchable
  `error:system_limit` in the calling BEAM process instead of growing an
  unbounded queue or stalling normal schedulers.

- `dreamvm daemon` `[cluster].seeds` background reconnect policy. When
  `[cluster].seeds` is non-empty in `dreamvm.toml`, `dreamvm-node`'s cluster
  manager periodically re-dials configured seeds and dropped peers
  (`crates/dreamvm-node/src/cluster.rs:584-621`) as an additive daemon-mode mesh
  feature. When `[cluster].seeds` is empty (including all `erl`-compatible CLI
  invocations and `net_kernel:connect_node/1` sessions), background reconnect is
  disabled so pure-BEAM distribution and `global_group` observe OTP's manual
  reconnection semantics unchanged.

- Message match-spec association removal during event evaluation cleanly drops
  trace emission rather than segfaulting. When a match specification action such
  as `{disable_trace, Flag}` or `{disable_trace, [all]}` clears the last active
  trace flag for a process during message send or receive event evaluation, OTP
  29.0.5's `clear_tracer_ref` and `delete_tracer_ref` unlink and free the tracer
  reference, setting `ref->session = NULL`. When `{message, false}` is omitted,
  OTP's `trace_send_session` / `trace_receive_session` proceeds to call
  `is_tracer_ref_enabled` and dereferences `ref->session` at
  `erts/emulator/beam/erl_trace.c:3330`, crashing ERTS immediately with
  `SIGSEGV` (exit code 139). DREAM avoids this crash: removing the process's
  trace association during event evaluation drops trace message emission cleanly
  for that session and completes the send or receive normally, without treating
  the absent association as a semantic failure or raising `error:system_limit`.
  Pinned by
  `dream_trace_event_pattern_diff::send_message_match_spec_association_removal_case_c_divergence`;
  recorded in `upstream-issues.md`.

- Custom NIF tracer meta callback ABI avoids out-of-bounds stack read. In OTP
  29.0.5 (`erts/emulator/beam/erl_trace.c:1234`), `erts_call_trace` invokes
  `call_enabled_tracer` with `TRACE_FUN_T_CALL` (`trace_call/5`) instead of
  `TRACE_FUN_E_CALL` (`enabled_call/3`) over a 3-element stack array
  `argv = {tag, ERTS_TRACER_STATE(tracer), t_p_id}`. If the custom tracer NIF
  exports `trace_call/5`, `erts_tracer_nif` invokes it with `argc = 5`, reading
  two uninitialized words past `argv[3]`. If `trace_call/5` is omitted, OTP falls
  back to `enabled/3`, meaning `enabled_call/3` is never queried by OTP. A
  related defect in `erl_trace.c:3405` (`erts_is_tracer_ref_proc_enabled_send`)
  passes `TRACE_FUN_T_SEND` (`trace_send/5`) instead of `TRACE_FUN_E_SEND`
  (`enabled_send/3`). DREAM diverges intentionally for memory safety: the
  enable probe queries `enabled_call/3` (falling back to `enabled/3`) with 3
  arguments, and trace event delivery queries `trace_call/5` (falling back to
  `trace/5`) with 5 arguments. Qualified and pinned by
  `crates/dreamvm-sched/src/selected_tracer_callback.rs` unit tests,
  `dream_trace_meta_diff`, and
  `dream_native_call_trace_and_profile_diff`; recorded in
  `upstream-issues.md` and `upstream-footguns.md`.

- Match-variable rewriting preserves canonical map invariants and rejects duplicate normalized keys. Ordinary conditional whole-source rewriting is supported for table and trace match specifications. Pinned OTP can additionally preserve duplicate keys when distinct source atoms normalize to the same numbered label: under head `'$25'`, a constant map with keys `'$0'` and `'$4294967296'` retains size 2 and both `'$0'` entries in its list and ETF representation. DREAM's canonical builder detects the collision and refuses compilation rather than silently collapsing entries or producing a malformed map with duplicate keys, intentionally preserving canonical map invariants. Recorded in [upstream footguns](../process/upstream-footguns.md#ets-match-spec-compaction).

### Open work and follow-ons

The detailed rows above are authoritative for what each deviation is. Any newly
discovered `ADDRESS` or `VERIFY` gap against pinned OTP is treated as a bug to
close with a differential test against live OTP, prioritizing silent wrong
results and resource/lifecycle failures ahead of loudly missing features.

The generated status pages — [OTP](conformance/otp.md) and
[Elixir](conformance/elixir.md) — render the same baselines as a per-suite
view, so "how far along is DREAM" has an answer that regenerates rather than
being remembered.

The upstream conformance corpus is now a second source of rows. Its per-case
baselines under `crates/dreamvm-cli/tests/oracles/corpus/` classify every
recorded divergence with this register's taxonomy, and a case that stops
diverging shows up in a regeneration diff — which is the signal that a row here
can close. The baselines record what a suite observed; this register stays
authoritative for what the deviation *is*.
