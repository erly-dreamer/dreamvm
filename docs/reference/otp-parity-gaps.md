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

> **Two crash-avoidance deviations**, both where OTP crashes rather than answering.
> `socket:ioctl(S, sifflags, _, Flags)` with a flag map OTP cannot encode
> segfaults OTP 29.0.5; DREAM returns the `{error, {invalid, {ioctl_flag, _}}}`
> that OTP's own encoder built and stays up. A hand-assembled `bs_init_writable`
> with a valid OTP-small hint above DREAM's binary limit
> enters OTP's fatal binary allocator; DREAM raises catchable
> `error:system_limit` before allocating. These choices favour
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

| Item | Where | Why it diverges | Notes |
|---|---|---|---|
| Direct `prim_inet:open/3,4` linked-driver protocol remains incomplete | `dreamvm-bif-inet`, `dreamvm-port` | Ordinary `gen_tcp`/`gen_udp` and their backend aliases now return canonical Ports backed by native sockets, removing the former Resource-versus-Port obstacle. Direct `prim_inet:open/3,4` enters the loaded OTP linked `tcp_inet`/`udp_inet` protocol. Its original descriptor now carries setup, command, receive and supported option operations through same-Port canonical backing. Initial FDOPEN now attaches external TCP/UDP descriptors without taking ownership or implicitly shutting them down on wrapper close. Remaining applicable tails include repeated FDOPEN replacement, IGNOREFD, TCP UNRECV, SETNAME/SETPEER aliases, legacy interface/service queries, empty UDP CONNECT disconnect and remaining variable options. | High-level canonical birth and raw socket callbacks do not establish parity for that direct linked-driver route. Repeated attachment must preserve the original pending receive token and timeout before later I/O consumes the replacement donor. Complete its existing descriptor protocol and rerun the affected cases; no Resource-returning replacement or restored registry shadow is required. |
| Match-variable rewriting can produce malformed maps in OTP | `dreamvm-ets` | Ordinary conditional whole-source rewriting is supported for table and trace match specifications. Pinned OTP can additionally preserve duplicate keys when distinct source atoms normalize to the same numbered label. Under head `'$25'`, a constant map with keys `'$0'` and `'$4294967296'` retains size 2 and both `'$0'` entries in its list and ETF. DREAM's canonical builder detects the collision and refuses compilation rather than silently collapsing entries. | The malformed-map result remains unresolved. Preserve the complete source and a typed refusal until its required observable behavior can be reconciled with canonical map invariants. OTP's separate in-place large-HAMT rewrite can retain old hashes; both observations are recorded in [upstream footguns](../process/upstream-footguns.md#ets-match-spec-compaction). Neither source transformation alone nor refusal establishes malformed-map parity. |
| Importing a valid serialized regex recompiles its edited fallback fields | `dreamvm-bif-erlang` selected regex import | Given the same OTP-exported version-1 pattern bytes, OTP runs the serialized program even if its original-source or original-options tuple fields are edited. DREAM recompiles those fallback fields, so changing a caseless `abc` export to source `xyz` or options `[]` changes a match for `AbC` into `nomatch`; OTP still matches. The unedited export matches on both engines. | Header and CRC validation does not establish serialized-program equivalence. OTP `erl_bif_re.c::re_import_1` uses the decoded program when decoding succeeds and consults source/options only after an unsupported-format result. The optional PCRE2 backend owns a safe `pcre2::bytes::Regex`, whose current API exposes neither deserialization nor adoption of decoded code. Raw decoding cannot populate its private code owner, so exact imported-program execution needs a safe owned-code API and a separate safety and ownership decision in the [regex scope](../crates/dreamvm-bif-erlang.md#regular-expressions). Portable unknown-version exports use OTP's fallback contract and do not close this obligation. |
| Large-operation scheduling qualification remains incomplete | `dreamvm-sched` / `dreamvm-bif-maps` | `finish_loading` parses and lowers modules on the existing code-service worker, so that work does not occupy the BEAM scheduler. Its scheduler-owned installation still scans and activates the complete candidate batch in one service turn. The four map constructor and enumeration APIs already use the original yielding-BIF mechanism and retain their BIF scheduling identity. Original-cardinality completion and fairness remain unqualified; a `from_keys/2` control has entered the actual BIF and observed a target-MFA yield and resume with co-scheduled tracer progress without completing within the original cap. | Preserve the original code-service claim and atomic publication when bounding installation work. The existing cold-load progress regression covers worker offload, not the complete installation scan. Further map qualification must retain the upstream cardinalities, result assertions and caps. The direct decode regression consumes the same stock-produced map ETF on both engines, separating valid-input acceptance from operation completion. Valid million-entry map decoding now returns its full cardinality, which does not establish enumeration or constructor completion. Do not infer a missing continuation or invent another runtime mechanism from an incomplete control. |
| Sequential-trace tokens on distributed spawn | `dreamvm-distribution` | `DOP_SPAWN_REQUEST_TT` (op 30) and `DOP_SPAWN_REPLY_TT` (op 32) carry no token, so a trace crossing a distributed spawn loses its link. | One wire signal is *two* seq-trace events: the sender advances its serial twice, and the receiver steps back one for the request event before restoring. Installing the token without that arithmetic leaves a silent hole rather than an obvious break, so this needs a live-peer differential. The exact OTP 29.0.5 arithmetic for the accepted and refused paths is recorded in `backlog.md` so it is not re-derived. A design question is open: DREAM decodes the argument list in the router instead of delivering it to the child as a message, so OTP's second seq-trace message has no direct counterpart. |
| `erl_debugger` deep frame / x-register inspection | `dreamvm-interp` | `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, and `peek_xreg/3` are unavailable. Attach, breakpoints, auto-hit, suspend, resume, `breakpoints/1,3` enumeration, and `breakpoint/3`'s line-level taxonomy are complete. | Two substrates, both waiting on the register-storage and call-convention decisions in the runtime architecture program: a register snapshot taken at the suspend point, and a frame view over DREAM's separate call and Y stacks. Answering from an approximation would be a false-parity mock, so these raise `undef` until the substrate exists. Executable-line data is available (`DreamModule::line_map` plus `breakpoint_lines`), which is what backs enumeration and the line-level verdicts. Separately, `breakpoint/3`'s `{unsupported, Module}` needs OTP's load-time instrumentation-flag snapshot, which DREAM does not model; see `backlog.md`. |
| Remaining modern-socket option levels and multihoming entry points | `dreamvm-bif-inet` | The modern host's option table matches OTP's at every level it serves. The `socket`, `ip`, `ipv6`, `tcp`, and `udp` levels are hosted from one declarative table with OTP's four value codecs, and the ten structured IPv4 options that needed per-option decoders rather than table rows are closed: `{ip, add_membership \| add_source_membership \| block_source \| drop_membership \| drop_source_membership \| msfilter \| mtu_discover \| multicast_if \| pktoptions \| unblock_source}`. 81 option names are advertised, and the advertised sets are now IDENTICAL to the pinned OTP's rather than merely non-conflicting (`comm` empty in both directions). `socket:supports(options)` still omits the 37 names the pinned OTP itself reports unsupported, so its list is shorter than OTP's 118. What remains at this row is the modern `{sctp, ...}` level, which has NO ORACLE on the pinned toolchain: that build is compiled without `HAVE_SCTP`, never registers `optLevelSCTP`, and answers the same structured error DREAM does for every `{sctp, _}` name. `setopt_native/3`, `getopt_native/3`, `bind/3`, `peeloff/2`, `socknames/2`, and `peernames/2` are still not intercepted and raise `error:notsup` from `prim_socket.erl`'s stub. | Every named family from the previous row is closed and differential-locked in `dream_socket_modern_ops_diff`: `ioctl/2,3,4` with its request and flag capability tables, `open/1,2` fd adoption with `{socket, domain}`, `{socket, acceptconn}` and `{otp, fd}`, `sendv/3`, `sendmmsg/4`, stream `sendmsg`/`recvmsg`, the IPv4 receive-ancillary controls with live cmsg decode and encode, and the nine IPv6 protocol toggles. Two of the row's entries did not survive contact: `{socket, type}` already worked, and "timeouts" was not a gap at all, because OTP refuses `{socket, rcvtimeo}` and `{socket, sndtimeo}` itself (esock owns its own timing). Closing the rest is the same table-driven work, measured against live OTP the same way. The structured IPv4 group is differential-locked in `dream_socket_ip_structured_opts_diff` (17 probes, byte-identical). Closing `{sctp, _}` is gated on a pinned Erlang rebuilt with lksctp-tools, the same prerequisite as the `gen_sctp` row. |
| `gen_sctp` address-bearing options and `connectx_init` | `dreamvm-bif-inet` | The classic module is hosted natively: open, listen, blocking `connect` on the `comm_up` notification, `connect_init`, send, receive, `eof`, `abort`, `peeloff`, notification decoding, the active `{sctp, ...}` message, and the scalar and fixed-layout `sctp_*` options were measured to match OTP 29.0.5 on a host whose pinned OTP could open an SCTP socket. That is not the current development host: `netinet/sctp.h` and `libsctp` are absent there, so the pinned build's classic inet driver answers `{error, eprotonosupport}` to every open and `dream_gen_sctp_diff` skips with a notice instead of comparing. The kernel hosts SCTP and DREAM uses it; only the oracle is missing. Installing `lksctp-tools` and rebuilding the pinned Erlang restores the comparison. `sctp_primary_addr`, `sctp_set_peer_primary_addr`, `sctp_peer_addr_params`, `sctp_status`, and `sctp_get_peer_addr_info` answer `{error, einval}`, and `connectx_init/3,4,5` answers `{error, enotsup}`. | The five options embed a `sockaddr_storage` under a `packed, aligned(4)` attribute whose offsets DREAM does not reproduce; a mis-encoded value would be accepted by the kernel while meaning something else, so they refuse loudly. `connectx_init` needs `sctp_connectx(3)`, a libsctp helper with no `socket(2)` equivalent. Close them with live-association differentials. |
| BIF `error_info` maps still disagree across `erlang`, `code`, `atomics`, and `re` | `dreamvm-bif-erlang` / `dreamvm-interp` | OTP attaches an `error_info` map to a BIF's `badarg` describing which argument was wrong and why; `erl_error` renders it into the message a user actually reads. The class and reason are right throughout; the explanation is absent, or blames the wrong argument. | The totals here are the last broad measurement before the separately locked `counters` closure, not a current recount. Eighteen upstream suites define an `error_info/1` case; eleven drive it through `error_info_lib` and the rest carry a private copy. Swapping that helper for one that PRINTS each `{Module, Function, Args}` triple's rendered exception turns all of them into a probe that runs unchanged on both engines: 828 calls across the thirteen suites that need no live peer, of which 210 diverged across 86 functions. Two shapes explained everything closable at this layer: a missing `#{module => FormatModule}` marker on the functions OTP implements in ERLANG (`badarg_with_info/1` / `error_with_info/2` call sites), and a missing `cause => badopt`, which selects a whole formatter branch rather than adding a line. In that measurement, 66 calls across 16 functions were closed and locked by `dream_error_info_enumeration_diff`. What is left is NOT one shape: 53 `erlang` BIFs (110 calls, `exception_SUITE`) each need their own argument-by-argument comparison, five `code` coverage-mode BIFs raise without the frame OTP synthesises or are unimplemented, `atomics:new/2` still misses the option cause and the `system_limit` class for an oversized array, and six `re` entry points differ only in the regex engine's own compile diagnostic (a DEFERRED `c-pcre2` matter, not an `error_info` one). The local `counters` BIF semantics are differential-locked separately, including those classes, option metadata, and `sub/3`'s decrement-first `badarith`. |
| `erts_debug:size_shared/1` has no provider | `dreamvm-bif-erlang` / `dreamvm-term` | The loaded OTP wrapper raises `undef` because the native provider is absent. Exact unique semantic word counts and literal exclusion remain unimplemented; the prior claims of a literal result of 3 and complete runtime-term sizing do not describe the current surface. | Current real-bytecode controls agree with pinned OTP for runtime-built degenerate `lists:merge/umerge` aliases, distinct rebuilt lists and repeated module-literal identity. These do not supply a size observer. The complete source-owned cut needs unique object visitation, literal exclusion, flat-map key-tuple provenance and merged HAMT node identity across related map versions. Existing binary lease and window identities provide their source authority. Physical C1 allocation sizes are a different quantity. See the [term scope](../crates/dreamvm-term.md#unique-semantic-size-observation). |
| Late debugger enablement and load-time instrumentation snapshots | `dreamvm-interp` / `dreamvm-bif-erlang` | Selected `erl_debugger:supported/0` follows the VM's exact `+D` boot flag, but `erts_debug:set_internal_state(debugger_support, true)` does not yet enable the debugger after boot. DREAM does not retain OTP's per-module instrumentation snapshot, so a module loaded before late enablement cannot produce OTP's `{error, {unsupported, Module}}` breakpoint verdict. | OTP `erl_bif_info.c::erts_debug_set_internal_state_2` enables the flag dynamically and `emu_load.c` snapshots `erts_debugger_flags` into each loaded code header. Close this with a selected internal-state transaction plus code-generation metadata, then compare before/after-load breakpoint verdicts. |
| Elixir `fprof` full-suite qualification remains incomplete | `dreamvm-interp` / `dreamvm-trace` | Public evaluated-expression, script, callers and both sort task modes pass the original MapSet count and nonnegative accounting assertions against paired pinned OTP controls, without negative-counter diagnostics. The complete upstream ExUnit helper remains unqualified, so its recorded corpus failures are unchanged. | Local BEAM and synchronous native returns identify their original caller, and the Enum/MapSet per-MFA call and return-to counts agree. Complete trace-stream parity and custom tracer retry chronology remain unqualified. Built-in Port call and terminal clocks preserve the qualified file stream order. |
| `call_memory` allocation quantity is incomplete for binary and cold construction | `dreamvm-gc` / `dreamvm-term` | Selected call-memory marks read the sole monotonic process-heap counter. Committed tuple, cons and canonical identity construction and fresh imports contribute semantic BEAM word costs; preparation, refusal, reused coordinates, module literals and GC relocation do not. The real tprof probe now matches pinned OTP for direct tuple/cons allocation as well as call counts. Direct binary construction, other cold classes and integers represented inline by DREAM but boxed by OTP still need their semantic allocation costs. | Finish costs at the existing admitted build and import seams, using operation provenance for fresh carriers, shared windows and representation-only sources. Physical C1 storage or descriptor sizes cannot stand in for OTP allocation words. Keep the existing pinned `profile.tprof_test` cases as evidence for BIF allocation, rather than treating the earlier zero-counter mechanism as current. |
| File trace-port support is non-wrapping | `dreamvm-port` / `dreamvm-sched` | `dbg:trace_port(file, Name)` writes OTP frames to a regular file. Flush acknowledges prior output, close releases the descriptor, and `dbg` reads the resulting events. Explicit Mix `--trace-to-file` produces the expected call counts without negative-counter diagnostics. | Writes are synchronous and flush does not promise filesystem durability. Wrapped commands and special files are refused. Port trace-delivered cutoffs, custom callback retry chronology and complete trace-stream parity remain unqualified. |
| One `sofs` documentation example diverges | `dreamvm-interp` | A `-doc` example in `sofs` does not reproduce OTP's result under `ct_doctest`. | Only became visible once `re:run` honoured `dupnames`: before that every doc block was skipped as unrunnable, so this was hidden rather than absent. Not yet isolated to a call. The same unblocking makes every other suite's doc examples real coverage. |
| Healed-partition hand-back in the distributed application controller | `dreamvm-sched` `dreamvm_dist_ac.erl` | DREAM's `{nodeup,_}` clause reconciles a healed partition by handing the application back; real OTP `dist_ac` has no `nodeup` clause and deliberately does not. | An additive-looking behaviour that pure-BEAM code can observe, so it needs either removal or an explicit intentional-deviation entry. Not yet provable either way here: `ClusterLab` cannot sever a link without the seed dialer redialing, so a true partition/heal differential is unbuildable against the current harness. The harness gap is the first thing to close. |
| Embedded OTP has no readable physical installation tree | `dreamvm-cli` / `dreamvm-interp` / `dreamvm-code-server` embedded archive | CLI startup now retains its selected installation root in the original VM init metadata, and `code:root_dir/0`, `code:lib_dir/0`, and the init root argument stay consistent across code-path prepends. An embedded runtime still names the virtual `/__dream_embedded_otp__` archive, not an on-disk `erts-<vsn>` tree. Hosts that omit installation metadata also retain the existing code-path-derived fallback, which does not establish a fixed installation root. | `mix release` with `include_erts` copies files out of the reported installation, so CLI root stability alone does not qualify that consumer. The readable runtime-tree decision and metadata-absent host startup remain open. Raw explicit `-root` precedence also needs compatibility-launcher versus sole-root release-entry qualification; fixed selected-source metadata does not settle that argument boundary. Historical release failures need fresh qualification after those boundaries are complete. |
| A `?CT_PEER()` peer lacks the ERTS-preloaded processes and `standard_error` writer pair | `dreamvm-cli` boot composition | The actual distribution subtree now registers `net_sup`, `auth`, and `erl_epmd` around the native `net_kernel` child. Remaining differences are `erl_prim_loader` and `erts_code_purger`, replaced by DREAM's own code server; `inet_gethost_native` and `inet_gethost_native_sup`, whose resolver work DREAM performs natively; and `standard_error_sup` and `standard_error_writer`, where DREAM registers one native io server. | `dream_ct_peer_diff::peer_registers_the_same_kernel_processes_as_otp` derives the required names from the pinned OTP peer and tolerates only these remaining boundaries. It also pins the peer executable to the build under test through the launcher's compatibility-command path. |
| Historical pre-C1 interpreted Erlang ran 15-65x slower than C BEAM, worst on `io_lib:format` | `dreamvm-interp` `run_slot` / `dispatch_resolved_mfa`, `dreamvm-term` register and heap churn | Historical pre-C1 evidence, not a current profile. Measured as instructions:u per operation on both VMs from the same fixture, release, P-core pinned, boot removed by a two-point slope: `io_lib:format("~s", ["hello world"])` 65x, `persistent_term:get/1` 33x, `ets:lookup/2` 19x, `lists:reverse/1` over 100 elements 16x. A fully-qualified `M:f/1` loop into ordinary Erlang is NOT in that set: the JIT compiles it and it costs 172 instructions an iteration, faster in wall terms than OTP. The gap concentrates in two places. Calls that reach a BIF or an interpreter intercept pay the MFA funnel (`dispatch_resolved_mfa` is 9-13% of the `ets:lookup` and `persistent_term:get` profiles). Everything else is term and heap churn: `Region::bump` plus `drop_word` are 17.5% of the `io_lib:format` profile, and `drop_word` is reached mostly from `store_register`, so every register write drops the old term and clones the new one where C BEAM copies a word. | This subsumes the earlier "synchronous `logger_std_h` write is ~65x slower" row, which attributed the cost to the logger write path; it is not there. Three costs have been removed so far, each measured as instructions:u with three runs a side and under 0.03% spread: two `String` allocations per external call in the BIF-table probe (-16.4% on external-call-bound code), an O(n) function-list scan per JIT-hooked local call (-5.6% on `io_lib:format`), and the ordered intercept chain now skipped for modules no arm can claim (-9.5% on `ets:lookup`, -2.9% on `persistent_term:get`, -1.6% on `io_lib:format`). Cumulative on this lane: `io_lib:format` -7.1%, `ets:lookup` -9.5%. C1 removed the per-register owning-term drop and clone mechanism. These profiles preserve the historical cause; current tagged-word validation, allocation and resident costs require current measurements and do not authorize restoring the retired representation. Raising the per-slot reduction budget five-fold moves none of these rows, so per-slot scheduler overhead is not part of this gap in a single-process VM. |
| A BIF reached through `call_ext` pays the call instruction on top of its own declared cost | `dreamvm-interp` `StandardCost::cost` plus the `#[bif]` macro's post-body charge | DREAM charges 1 for the `CallExt` that reaches an external BIF and then charges the BIF's `#[bif(cost = N)]` on top. OTP's `call_light_bif` charges once for the whole thing (`emit_call_light_bif_shared` does one `a.dec(FCALLS)`), and a BIF has no bytecode ingress to charge a second time. Measured as marginal reductions per loop iteration, `(reds(2N) - reds(N)) / N` at N=1000, same `.beam` on both engines: `erlang:phash2/2` in a tail-recursive loop costs 3.0 on DREAM against 2.0 on OTP (one for the loop's own tail call, one for the BIF). | Surfaced by the per-call reduction model; the old per-instruction noise hid it. Pinned by `crates/dreamvm-cli/tests/dream_reduction_model_diff.rs`, which states OTP's number first so a moved oracle fails rather than silently repinning DREAM. The whole call-boundary model itself now matches: thirteen of fourteen measured rows are exact, this is the fourteenth. |
| A send's four reductions land in the process's own reduction counter, where OTP hides them | `dreamvm-bif-erlang` `SEND_COST`, `dreamvm-sched` `run_loop` reduction fold | OTP charges a send through `ERTS_VBUMP_REDS(p, 4)` in `erl_send` (`bif.c`), which BOTH `!` and `erlang:send/2` reach, and it is not confined to the options-carrying `send/3`. `ERTS_VBUMP_REDS` (`bif.h`) does two things: it subtracts 4 from `p->fcalls`, shortening the slot, and it adds 4 to `erts_proc_sched_data(p)->virtual_reds`. Every reduction *readout* subtracts `virtual_reds` back out: `erts_current_reductions` returns `REDS_IN(c_p) - reds_left - virtual_reds` (`beam_common.c`) and schedule-out folds `actual_reds = context_reds - reds - esdp->virtual_reds` (`erl_process.c`). So the four shorten the slot but are invisible to `process_info(P, reductions)` and `statistics(reductions)`. Measured as marginal reductions per loop iteration at N=1000, `P ! M` and `erlang:send(P, M)` both cost 2.0 on OTP: one for the BIF call, one for the loop's tail call, zero for the send itself. DREAM has no virtual-reductions concept: `SEND_COST = 4` is charged straight into the tally, so the operator form costs 5 and the BIF form 6. | `SEND_COST = 4` is correct as a *budget* charge and must stay; the gap is the missing virtual-reduction split, not the constant. Closing it means a per-slot virtual-reduction accumulator alongside `fcalls` that the `spent` fold in `dreamvm-sched`'s `run_loop` subtracts, mirroring `esdp->virtual_reds`. OTP applies the same split at two other sites, `erl_proc_sig_queue.c`'s signal handling on behalf of another process and `erl_gc.c`'s abandon-heap path; ordinary GC cost is NOT virtual and DREAM's GC charge is already right. Pinned by `send_costs_match_otp_operator_and_bif_forms` in `dreamvm-interp`. |
| Map iteration over a large map is quadratic | `dreamvm-term` map comparison, `imbl` HAMT iteration | With the GC's from-space quadratic fixed, `binary_SUITE`'s `t2b_deterministic` still pins a thread at 100% CPU and 3.29 GB. Profiled with matching symbols on the pinned thread: 77.3% `imbl::nodes::hamt::Iter::next`, 9.6% `compare_fast_path`, 7.6% `tagged::view`, 3.9% `compare_terms_iterative`. That is a HAMT walk with term comparison inside it, on a map of 1,000,000 entries. | Distinct from the GC defect it was hiding behind, and it survives that fix, so it needs its own isolation: the profile names the shape (a walk per comparison) but not yet the call site that drives it. `term_to_binary` on 1,000,000-key maps was separately measured at 1.8 to 13.4 seconds and is bounded, so the encoder is not the quadratic term. |
| Three wake seams the trap-completion audit could not clear | `dreamvm-sched`, `dreamvm-host-runtime` | Recorded so the audit's negative space is not mistaken for a clean bill. (1) `lifecycle::set_net_ticktime`: the host-runtime path answers through `HostOpSender` and pokes, but the `dreamvm_internal` BIF awaits the oneshot from `net_ticktime_state.request` directly, and that filler could not be traced to a poke. (2) `HostOpSender::without_wake_in_domain` deliberately does not poke, with five production call sites in `dreamvm-host-runtime` justified in prose as "a synchronous driver that never parks"; that claim is **unverified**. (3) `dist_inbox_notify` is consumed only by the daemon's idle select, and neither `do_park_until_next_timer` nor `do_park_for_io` arms it. | Everything else in the audit is positively accounted for: the `native_trap` future and blocking arms both poke before the task finishes, the port crate pokes via `data_notify`, `sibling_ack_trap` pokes through `try_route_cross_sched` on both branches, the fiber registry is self-driven, and the io-request traps have no cross-thread producer. Also noted while auditing: a **panicking** producer never reaches `store_and_wake` and resolves through the `Dead` arm only at the next backstop park, which is bounded rather than a hang. |
| Asking a sibling scheduler about a process costs a round trip where OTP reads the record in place | `dreamvm-sched` cross-scheduler coordination transport, `dreamvm-process` per-scheduler process tables | `process_info(P, K)` for a `P` homed on another scheduler is a request signal to that scheduler and a reply signal back, two thread wakeups, measured at 7 us against OTP 29.0.5's 0 to 1 us at `+S 8`. OTP mostly does not send a signal at all: `erl_bif_info.c::process_info_bif` calls `erts_try_lock_sig_free_proc(pid, locks, &state)` for a target other than self, and on success reads the target with `erts_process_info` on the caller's own thread. It falls back to `erts_proc_sig_send_process_info_request` plus `ERTS_BIF_PREP_TRAP1(erts_await_result)` only when the try lock is busy, or the target is exiting or flushing signals. A parked target takes the in-place path, which is why OTP charges the same for a local and a remote target. | This is the residual after the round trip itself was fixed (it used to cost 2078 us because the resolved trap was not polled until some later slot). What is left is architectural, not a stall: DREAM gives each scheduler private process records, so there is nothing for a sibling to lock and read. Closing it means a node-wide readable view of the layer-6 process record, which is a term-ownership and residency decision rather than a scheduler one, and it should not be attempted without one. The old `is_process_alive/1` shared-live-set timing is not a selected-boundary precedent: selected liveness now takes the OTP-ordered request and caller-ingress reply path, so that legacy measurement needs a separate rebaseline. Pinned meanwhile by `dreamvm-sched/tests/cross_sched_process_info_resume.rs`, which proves that a sibling reply resumes the requester in the same scheduler slot without relying on a wall-time comparison. |
| The io-protocol read path is at least 30 times slower than C BEAM | `dreamvm-bif-erlang` io request handling, `dreamvm-interp` | Measured on `io_proto_SUITE`'s `unicode_options_gen`, which drives `io:get_line/2` and `io:get_chars/3` with `read_ahead` over 9 KB files in seven unicode encodings. C BEAM finishes all 84 read iterations in **7.98 seconds**; DREAM was still running after **four minutes**, having completed 16 of 84, progressing in order and still on the smallest chunk sizes while OTP had already reached chunk 8193. `perf` on the two busy scheduler threads names `dreamvm_interp::peek_int_operand`, `dreamvm_term::arena_kernel::Region::relocate_live_boxes_to`, `copy_tree_word` and the allocator: a running BEAM program doing GC and interpreter work, not a stall. | Found while disproving a wedge. The abort DREAM reports is `driver wedged after the run queue drained` and a process parked in `done/1` with `mbox=2`, which reads as a lost wakeup and is not one: the two scheduler threads were in state `R` at 100 percent CPU with RSS flat, and the parked process is legitimately waiting on reader processes that are still working. The case sets its own `ct:timetrap({minutes, 30})`, so Common Test never kills it and the harness `budget_secs` is what ends the suite. That makes this a quantified throughput target (7.98 seconds against minutes) rather than a liveness defect, and it is a plausible contributor wherever a suite reading through the io protocol looks like it hangs. |
| The corpus driver's cookie handling leaves `slave`-started children unauthenticated | `xtask` corpus runner | The driver clears `ERL_FLAGS` so `peer` children avoid a duplicate `-setcookie`. `slave` passes no cookie of its own, so its child authenticates with the home cookie against a corpus-cookie master and is rejected. **Both engines** now spend `slave`'s 32 second timeout and fail identically. | Parity is honest here and the cases are simply not exercised, which is the distinction the `Unknown` column exists to preserve. A private per-run `HOME` carrying the corpus cookie would fix it, and would re-baseline considerably more than the five suites that exposed it, so it is worth sequencing deliberately rather than as a side effect. |
| Message match-spec association removal is unqualified | `dreamvm-trace`, `dreamvm-sched` | Send and receive patterns filter actual events through the TRACE evaluator. Supported send bodies include messages, silent, process dump, ordinary flag actions, and default-session tracer changes to a local process or built-in `erl_tracer` process State. The triggering event uses the changed destination. Receive patterns reject process-dependent trace-changing actions at installation. | Actions that remove the originating trace association during its own event evaluation remain unqualified and fail explicitly rather than publishing to a stale destination. Broader action, custom tracer State, and removal behavior require focused source-backed differentials. |
| `trace_bif_SUITE:trace_on_and_off` burns two cores for over twenty minutes | `dreamvm-trace` | The case body is five `trace/3` calls. It is alive and progressing rather than wedged, confirmed by sampling `/proc` rather than by inference. The likely cause is the dummy session's `{'_', '_', '_'}` wildcard forcing the slow call path. | This is why `trace_bif_SUITE` has no verified verdict yet, and it is a throughput question rather than a correctness one, which wants different work from the rows around it. |
| `max_heap_size` enforcement lacks OTP's prospective-heap-block charge outside the mailbox path | `dreamvm-sched` run-loop enforcement, `dreamvm-gc` sizing | OTP's check charges young usage PLUS the new heap block the collection would allocate (`erl_gc.c` minor/major max-heap blocks), so C BEAM kills once usage reaches roughly half the limit. DREAM's charge is max-of-live/peak/reservation words; the structural inbox walk supplies an equivalent second charge for an on-heap mailbox (differential-locked, `dream_max_heap_size_mailbox_diff`), but a process whose weight is its own live data has no such term. Selected off-heap accounting is already exact despite its uniform physical RegionSet storage: every collection advances parallel semantic limits after subtracting direct graph words exclusively reachable from the verified message and live sequence-trace-label roots, and the optional `include_shared_binaries` charge separately subtracts their exclusive refcounted-binary payload. The real-fixture coverage pins mailbox-flood survival, allocation reservation independent of physical mailbox storage, and shared-binary exclusion. That closure does not supply the missing prospective block for ordinary process-owned live data. Measured against pinned OTP at an explicit `garbage_collect/1` under an 8192-word limit: OTP kills a parked process holding a 3000-word list; DREAM keeps it alive through 8000 words. The interplay also cuts the other way under allocation churn with an empty mailbox: looping `lists:seq(1, 300)` garbage under a 4096-word limit survives on OTP (young stays small across frequent minors) but is killed on DREAM (young growth plus the pre-collection peak charge). | Closing this means modeling usage-plus-prospective-block at the check (DREAM has `young_limit`, stack words, and the pinned heap-size table) and aligning GC cadence enough that the peak charge does not overshoot; both directions need differential locks before the formula changes, since the on-heap mailbox-regime lock and selected off-heap exact accounting already pin their observables. |
| Selected native call tracing and profiling require differential qualification | `dreamvm-interp`, `dreamvm-jit-cranelift` | Historical pre-C1 inline and leaf hooks belonged to the retired native product. The current selected integer product declines nomination under active call tracing or profiling and observes the original code epoch, including the trace-pattern barrier. Native interrupts reconstruct ordinary bytecode state rather than continuing under a refreshed policy. | The historical dynamic `Apply` / `ApplyLast` omission was fixed by its ordinary call-entry seam and differential fixture. Retired inline controls are not current reproduction instructions. Current selected native activation and policy-transition coverage must be qualified against pinned OTP before this obligation is closed; source guards alone do not establish trace parity. |
| Optional custom meta callback ABI remains unclaimed | `dreamvm-interp`, `dreamvm-sched` | Canonical meta patterns emit independently of ordinary call flags and read back their tracer and source. Custom modules use the mandatory `enabled/3` and `trace/5` callbacks. The optional meta callback ABI differs in OTP's call probe and has no accepted DREAM compatibility proof. | The real-BEAM deferred-meta and custom Rustler tracer differentials cover the mandatory surface, including retained State and status removal. Qualify the optional ABI against pinned OTP source before extending that contract. |
| An intercepted MFA's `call` event is delivered after events its own body produced | `dreamvm-interp` `intercept_call_entry_trace` | Which arm of the ordered intercept chain claims an MFA is only decidable by running it, so the chain's CLOSING seam is the default emit point for the `call` event: everything it reports comes from the pre-chain snapshot and is exact, but it reaches the tracer after anything the body delivered, where OTP's export-entry breakpoint fires first. An arm that needs the other order now takes it: `commit_intercept_call_event` delivers the event at the arm's own claim point, where the claim is already decided and no predicate is duplicated. `erlang:send/2,3` to a port uses it, and so does `erlang:apply/2,3`, whose body re-enters the dispatch funnel for its target and so published the TARGET's `call` event first. What is left is the arms that have not been shown either way. | The cost of deciding every claim up front was measured and rejected: a `claims`/`run` split of ~30 arms founders on the third of them whose claim is not a function of `(M, F, A)` but of the argument registers and VM state (`process_info` needs a live-pid target and a servable key, `apply/2` an external closure in `X[0]`, `monitor/2` a wired port table, `heart` a `whereis`, `runtime_bif` the resolved caller plus prepared code), so a claim pass would have to repeat or forward those lookups. Buffering the body's deliveries and flushing them after the event was the cheaper alternative and is unsound: the call event only ever lands in the TRACER's mailbox, so a sound buffer has to hold every delivery into that mailbox, payloads included, because OTP's `do_send` traces before it queues and delaying only the trace event inverts that pair whenever the tracer is also the receiver. Delivering at the claim point moves nothing and inverts nothing. The remaining risk is an arm that delivers without committing, so it is enforced rather than remembered: a debug build counts intercept calls whose event is still owed and asserts in `route_trace_event_with_prepared_nif` that none is, which makes any such arm fail the suite instead of reordering silently. The `apply` pair is what it found: a `dbg:p(all, [call])` probe tripped it on a path no assertion covered. The 3500-test `dreamvm-interp` / `-trace` / `-bif-erlang` / `-port` sweep and the full workspace run are clean under it once those arms commit, which is evidence about the paths those tests reach, not a proof over all ~30 arms. `dream_intercept_send_trace_diff` pins the send arm's interleaving; `dream_intercept_profile_charge_diff` and `dream_native_dispatch_trace_diff` pin the charging and count halves. |

### VERIFY: behavior still to prove

No open rows. Common Test breadth was the last one: the `event_handler`
`#event{}` stream is differential-locked
(`dream_ct_event_handler_diff::dream_ct_event_handler_stream_matches_otp`), and
the distributed conventions (`?CT_PEER()` and `ct_master:run/1`) are locked by
`dream_ct_peer_diff` and `dream_ct_master_diff`, after the
`erlang:monitor_node/{2,3}` defect underneath them was fixed.

### FEATURE-FLAG: explicit optional capabilities

The C backends are default-off in both their leaf crates and the stock CLI,
exactly as ADRs 0026 and 0027 specify. Explicit feature builds are maintained,
but they do not make the default executable parity-complete. wx is a separate
host-capability gate.

| Item | Where | Shape |
|---|---|---|
| `re` PCRE2-only constructs (`\X` graphemes, `(?R)`/subroutines, `(?(DEFINE))`, CR/`\R` newline modes) | `dreamvm-bif-erlang` `re_pcre2.rs`; `c-pcre2`; ADR 0027 | The safe default is differential-locked for the subset it accepts. Explicit `c-pcre2` builds cover the PCRE2 tail; the optional harness has one environment-dependent compile-test defect, while its runtime assertions pass. Stock CLI builds do not enable it. |
| c-openssl exotic crypto (Ed448, brainpool/binary curves, DSS, SRP, RSA-X9.31) | `dreamvm-bif-crypto`; ADR 0026 | The optional suite passes under `c-openssl`; stock CLI builds do not enable it. X448 has moved to the safe default. Ed448 remains optional until a stable mature Rust backend exists. |
| **wx** (+ `observer`/`debugger`/`et`/`reltool` GUI frontends riding it) | `backlog.md` | See below. The GUI frontends ride the wx flag; the backends (`observer_backend`, `et_collector`, `reltool_server`, core `erl_debugger`) already auto-load and work. |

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
| Post-fullsweep heap sizing headroom | `dreamvm-gc` | DREAM grows the post-fullsweep heap to fit twice the survivor count where OTP passes the survivor count undoubled, reserving roughly double OTP's headroom. Deliberate but currently unmeasured: a tight one-table-step grow made a monotonically-growing live structure thrash major collections. An allocation strategy rather than observable-contract surface, matching the `min_heap_size` row below; [BEAM compatibility](../stewardship/beam-compatibility.md) grants DREAM its own allocation strategies. Whether the constant is *right* is a process-density question owned by the runtime architecture program's density gate, not a parity question, and it must be re-derived under the selected compacting word heap regardless. |
| Custom on-demand registrar transport callbacks | `dreamvm-node`, `dreamvm-host-runtime` | Actual OTP supervises `Mod:start_link/0` in `net_sup` and invokes `Mod:register_node/3` in its original `net_kernel` child. Default on-demand startup now uses those real wrappers and supervisors, including live environment validation and structured failures. A custom selected module starts under the real supervisor, but its native child explicitly refuses transport with `nodistribution`; rollback retires the supervisor and registrar child, without default-carrier fallback. The existing isolated native callback handle does not provide the required original-child execution context. |
| Default-composition `min_heap_size` post-GC floor not enforced | `dreamvm-process` | The default collector applies the flag only to initial capacity, so GC timing and `process_info` heap-size edges can differ. The selected collector enforces the process-local floor after ordinary collection; OTP-compatible hibernation may still compact below it. |
| Exact numeric value of large-map `erts_internal:map_next/3` paths | `dreamvm-bif-maps` | OTP encodes private ERTS HAMT trie positions in four-bit path elements; DREAM's persistent map uses `imbl` with different private geometry and encodes an index into its immutable iteration snapshot. Both expose non-negative integer paths with the same tuple/list continuation shapes, bounded chunks, invalid-type and negative-path errors, and complete immutable traversal. OTP's public `maps` API treats the path as opaque and only round-trips it. Direct callers can observe different numbers and representation-dependent results for hand-authored non-negative paths, so this is documented rather than claimed as exact path-value parity. |
| Backward (N-1) OTP stdlib selection | `backlog.md` | Post-1.0, and about running against older OTP, not a current-pinned-parity gap. |

### OUT-OF-DOMAIN: durable boundaries

Not parity gaps, but durable ownership boundaries:

- `erl_interface` / `jinterface`: C/Java client libs for external programs,
  never loaded in-VM.
- `erl_ddll`: arbitrary `.so` loading (safe-Rust posture, ADR 0025).
- General C-NIF ABI: ADR 0025 non-goal (the reason wx needs a dedicated
  exception).
- Hostile-tenant isolation: needs an OS/process boundary.
- C-BEAM internal observability: `runnable_ports`, lock counting,
  DTrace/SystemTap (ADR 0016).

<a id="intentional-deviations"></a>

### Intentional deviations: DREAM diverges deliberately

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

### Open work and follow-ons

The detailed rows above are authoritative for what each deviation is. Sequencing
belongs to the [OTP parity closure plan](../plans/otp-parity-closure.md), which
orders the ADDRESS rows by impact — silent wrong behaviour ahead of
loudly-missing capability — and records which items are held against the runtime
architecture program's pending register-storage and call-convention decisions.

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
