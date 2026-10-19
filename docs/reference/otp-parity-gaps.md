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

> **Three crash-avoidance deviations**, each where OTP crashes rather than answering.
> `socket:ioctl(S, sifflags, _, Flags)` with a flag map OTP cannot encode
> segfaults OTP 29.0.5; DREAM returns the `{error, {invalid, {ioctl_flag, _}}}`
> that OTP's own encoder built and stays up. A hand-assembled `bs_init_writable`
> with a valid OTP-small hint above DREAM's binary limit
> enters OTP's fatal binary allocator; DREAM raises catchable
> `error:system_limit` before allocating. When dynamic atom creation reaches
> the configured `+t` atom-table cap, OTP 29.0.5 aborts the entire emulator via
> `erts_exit(ERTS_DUMP_EXIT, "no more index entries in atom_tab ...")` whereas
> DREAM raises catchable `error:system_limit` in the creating process (or drops
> the peer connection on inbound distribution decode) and stays up. These choices favour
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
| Direct managed `data_publisher` GenCalls are partial | `dreamvm-host-runtime`, `dreamvm-bif-pg` | The selected public `pg:monitor_scope/1`, `pg:monitor/2`, and `pg:demonitor/2` BIF paths are implemented through the PG host. Separately, a managed scope process handles only the local `'$gen_call'` `{subscribe, {group, Group}}` used by `Fiber::pg_monitor`; direct scope-wide subscribe and unsubscribe requests are not implemented there. Foreign or stale subscriber identities are refused with `{error, {pg_error, host}}` only when the original reply route remains deliverable. | OTP 29 `data_publisher:handle_call/3` accepts `{subscribe, scope}`, `{subscribe, {group, Group}}`, and `{unsubscribe, Ref}`; subscription monitors the actual subscriber, returns a fresh Ref and snapshot, and removes a subscription on caller DOWN. `pg:demonitor/2` unsubscribes and flushes already-queued `{Ref, join|leave, Group, Pids}` messages. The host-side foreign/stale refusal is not the lexical `pg` BIF argument-error path. Preserve the existing public BIF behavior while completing the managed GenCall forms, caller lifecycle, reply tags, and unsubscribe/notification flush ordering. |
| `process_info` heap sizes after a receive omit the message's fragment words | `dreamvm-gc` sizing, `dreamvm-sched` message delivery | After a process takes a message that holds pids or references, pinned OTP reports `total_heap_size` above `heap_size` while the message's fragment is still attached (for example 233 and 239 for a three-word message on an off-heap queue). DREAM reports one figure for both, and for large messages its `heap_size` grows where OTP's stays put. | The differential `dream_send_identity_message_diff` pins DREAM's current placement so a delivery change cannot move it silently, and compares flat size and copy equality with OTP. Closing this needs OTP's attached-fragment accounting in `process_info`. |
| `erts_debug:flat_size/1` of a hash map differs from OTP's | `dreamvm-term` copied-word count, `dreamvm-otp-hamt` | A 40-pair map built by `maps:from_list/1` over small integers reports 156 words; pinned OTP reports 148. Flat maps up to 32 pairs agree. The count feeds a message's heap-versus-fragment placement. | Found while extending `dream_send_identity_message_diff`. The trie node accounting for 33 or more pairs needs the same differential at several sizes. |
| `process_info` heap sizes count copied module literals | `dreamvm-gc` sizing, `dreamvm-interp` literal import | A process that copies a large module literal reports its copied words in `total_heap_size` and `heap_size`; pinned OTP keeps literals in a separate area that no process heap size includes (233 to 514,837 words for a 20,000-entry literal). | An immutable literal range that collection skips and heap accounting excludes needs a descriptor kind, a skip rule in collection, a pre-release literal copy on purge, and a change to the literal-origin vector. Planned with the collector and purge work (S5). See [ADR 0060](../decisions/0060-slot-scoped-storage-access.md). |
| Copy-only `persistent_term` bindings retain identity and accounting gaps | `dreamvm-persistent-term`, `dreamvm-interp`, `dreamvm-term` | A map, native record, empty tuple, fun, resource or magic reference anywhere in a binding selects owning copies for its complete key/value graph. Those accepted values retain the original global-identity and caller binary-accounting gaps. Supported nonempty tuple/list/number/ordinary-identity/binary graphs retain their original value source through point lookup and the fresh `get/0` list/pair containers; snapshot keys keep ordinary copy purpose. | Original map expectations remain unchanged. Retained-value controls cover replacement and erase. Unread tuple/binary controls cover both queue modes, per-occurrence nested binary copies, unrelated literal aliases, complete payloads and the original accounting transitions. Native and lasting Taskless mailbox owning controls cover one accepted Major/Copy front, refusal/retry, complete roots and terminal cleanup. Broader off-heap binary-pressure timing remains unqualified in the [GC scope](../crates/dreamvm-gc.md#native-literal-release-and-unread-observations). See the [persistent-term scope](../crates/dreamvm-persistent-term.md) for the whole-binding capability. |
| Custom on-demand registrar transport callbacks | `dreamvm-node`, `dreamvm-host-runtime` | Actual OTP supervises `Mod:start_link/0` in `net_sup` and invokes `Mod:register_node/3` in its original `net_kernel` child. Default on-demand startup now uses those real wrappers and supervisors, including live environment validation and structured failures. A custom selected module starts under the real supervisor, but its native child explicitly refuses transport with `nodistribution`; rollback retires the supervisor and registrar child, without default-carrier fallback. The existing isolated native callback handle does not provide the required original-child execution context. | This is an internal original-caller execution gap. Supervising `start_link/0` alone does not qualify `register_node/3`; preserve refusal and rollback until that callback runs under its original child. |
| Direct `prim_inet:open/3,4` linked-driver protocol remains incomplete | `dreamvm-bif-inet`, `dreamvm-port` | Ordinary `gen_tcp`/`gen_udp` and their backend aliases return canonical Ports backed by native sockets. Direct `prim_inet:open/3,4` enters the loaded OTP linked `tcp_inet`/`udp_inet` protocol; its original descriptor carries setup, command, receive and supported options through the same Port. Initial FDOPEN attaches external TCP/UDP descriptors without taking ownership or implicitly shutting them down on wrapper close. Connected TCP repeated FDOPEN retains the original pending receive token, timeout and selected event; IGNOREFD gates active and passive reads. Qualified TCP controls now include current raw-accept option inheritance, retained accept-token active/passive input, multi-accept timeout progress, buffered SETOPTS completion, original output admission and ordinary busy-command exit/retry custody. The original full-role control also qualifies raw-Open and listener attachment, restoration and reuse through the same Port. Repeated UDP FDOPEN also preserves the original accepted passive receive token, timeout and old selected-event eligibility before current-descriptor input. The original post-timeout line control now qualifies retained buffered input and complete-packet receive accounting across FDOPEN; active/passive, buffered SETOPTS, length-header and HTTP neighbors use the same accounting frontier. Remaining FDOPEN obligations include other pending-operation/state combinations and post-timeout old-event eligibility. The original old-output-ready CONNECT control now matches pinned OTP's logical ok with peername enotconn, the false-readiness timeout arm and complete donor cleanup. Logical write-interest withdrawal controls canonical close queue discard independently of retained old registrations. The original linger control now qualifies authored normal flush policy across FDOPEN even when the replacement donor's kernel requests zero linger, with complete accepted output and both donors surviving. The original owned queued-output kill versus literal killed control now qualifies physical-prefix discard versus full flushing followed by peer EOF, despite identical visible killed reasons. Other linger/state, sendfile and kill/state combinations remain unqualified. The original owned literal-killed Closing control now qualifies ports membership, original name/connected/empty-link metadata and exact queued bytes after EXIT and monitor DOWN while output remains pending. New commands fail; complete accepted output and physical peer EOF precede final listing and info absence. The same Closing seat and Resource supply queries while graph and command admission remain withdrawn. Other Closing entry and trace combinations remain unqualified. The original inherited busy-send alarm control now qualifies infinite CONNECT retaining the existing finite alarm: expiry dispatches through the current Connecting role, completes its original reference, clears queued output and leaves the old send reply pending. The original passive borrowed timeout-close control now qualifies queue revocation, retained descriptor and Connected state, same-Port send reuse and donor survival; its exact physical prefix excludes the discarded logical tail. The original active borrowed timeout-close control also qualifies timeout-before-closed ordering, once-only closed notification, descriptor reuse with exit-on-close disabled, and normal Port exit with connected-owner unlink and surviving observer links when enabled; both branches discard the logical tail and preserve the donor. Terminal close now fixes the connected owner and surviving links before publishing its original closed notice, fencing an independently admitted ownership grant; stale preparation leaves the live Port unchanged. Descriptor-only close keeps ownership transfer available. The original passive owned timeout-close control now qualifies physical peer EOF after the exact accepted prefix, followed by same-Port FDOPEN, bidirectional reuse and borrowed donor survival. Actual registration retirement precedes owned fd release even while an old operation retains its readiness source; retired native/passive receipts cannot withdraw a reopened source. The original owned-active timeout-close control now qualifies both exit settings, physical prefix/EOF, connected-owner unlink and independent observer exit, same-Port borrowed reuse and a second timeout without a duplicate Closed notice. Lazy canonical active registration retains the original bank lender; native Resources keep their spawned reader. Other shared-alarm, pending-input and active/exit combinations and FORCE callbacks remain unfinished. TCP UNRECV, SETNAME/SETPEER aliases, legacy interface/service queries, empty UDP CONNECT disconnect and remaining variable options are also unfinished. | The committed descriptor differential covers connected replacement, donor lifetime, supplied family/type and readiness withdrawal. The original datagram replacement control now qualifies both old-readiness arms, timeout, descriptor restoration and donor survival without changing its OTP expectations or engine limits. The original full-role roundtrip and CONNECT controls are now qualified without changing their transcripts or engine limits. The qualified subsets do not close those roles or the complete linked protocol. Complete the original descriptor and pending-operation owners rather than substituting Resource-returning wrappers or restoring a registry shadow. |
| Match-variable rewriting can produce malformed maps in OTP | `dreamvm-ets` | Ordinary conditional whole-source rewriting is supported for table and trace match specifications. Pinned OTP can additionally preserve duplicate keys when distinct source atoms normalize to the same numbered label. Under head `'$25'`, a constant map with keys `'$0'` and `'$4294967296'` retains size 2 and both `'$0'` entries in its list and ETF. DREAM's canonical builder detects the collision and refuses compilation rather than silently collapsing entries. | The malformed-map result remains unresolved. Preserve the complete source and a typed refusal until its required observable behavior can be reconciled with canonical map invariants. OTP's separate in-place large-HAMT rewrite can retain old hashes; both observations are recorded in [upstream footguns](../process/upstream-footguns.md#ets-match-spec-compaction). Neither source transformation alone nor refusal establishes malformed-map parity. |
| Importing a valid serialized regex recompiles its edited fallback fields | `dreamvm-bif-erlang` selected regex import | Given the same OTP-exported version-1 pattern bytes, OTP runs the serialized program even if its original-source or original-options tuple fields are edited. DREAM recompiles those fallback fields, so changing a caseless `abc` export to source `xyz` or options `[]` changes a match for `AbC` into `nomatch`; OTP still matches. The unedited export matches on both engines. | Header and CRC validation does not establish serialized-program equivalence. OTP `erl_bif_re.c::re_import_1` uses the decoded program when decoding succeeds and consults source/options only after an unsupported-format result. The optional PCRE2 backend owns a safe `pcre2::bytes::Regex`, whose current API exposes neither deserialization nor adoption of decoded code. Raw decoding cannot populate its private code owner, so exact imported-program execution needs a safe owned-code API and a separate safety and ownership decision in the [regex scope](../crates/dreamvm-bif-erlang.md#regular-expressions). Portable unknown-version exports use OTP's fallback contract and do not close this obligation. |
| Large-operation scheduling qualification remains incomplete | `dreamvm-sched` / `dreamvm-bif-maps` | `finish_loading` parses and lowers modules on the existing code-service worker, so that work does not occupy the BEAM scheduler. Its scheduler-owned installation still scans and activates the complete candidate batch in one service turn. The four map constructor and enumeration APIs already use the original yielding-BIF mechanism and retain their BIF scheduling identity. Original-cardinality completion and fairness remain unqualified; a `from_keys/2` control has entered the actual BIF and observed a target-MFA yield and resume with co-scheduled tracer progress without completing within the original cap. | Preserve the original code-service claim and atomic publication when bounding installation work. The existing cold-load progress regression covers worker offload, not the complete installation scan. Further map qualification must retain the upstream cardinalities, result assertions and caps. The direct decode regression consumes the same stock-produced map ETF on both engines, separating valid-input acceptance from operation completion. Valid million-entry map decoding now returns its full cardinality, which does not establish enumeration or constructor completion. Do not infer a missing continuation or invent another runtime mechanism from an incomplete control. |
| `erl_debugger` remaining suspended execution contexts | `dreamvm-interp` | The four register/frame inspection providers support selected receive, hibernate, admitted BEAM call, native call and external BIF prebody stops. Tail BIF, post-body, compatibility, inline, trapped, internal-pressure and instruction-limit contexts, other coarse intercept guards and remaining native transitions need their actual authored context. | Retain the original executing generation, arranged register extent and caller frames at each producer. Bank capacity, GC roots and source-call arity cannot substitute for that context. An unauthored query currently raises `system_limit` without killing or resuming its target; this containment does not supply the missing OTP snapshot. Load-time instrumentation flags and late enablement remain separate obligations. |
| Remaining modern-socket option levels and multihoming entry points | `dreamvm-bif-inet` | The modern host's option table matches OTP's at every level it serves. The `socket`, `ip`, `ipv6`, `tcp`, and `udp` levels are hosted from one declarative table with OTP's four value codecs, and the ten structured IPv4 options that needed per-option decoders rather than table rows are closed: `{ip, add_membership \| add_source_membership \| block_source \| drop_membership \| drop_source_membership \| msfilter \| mtu_discover \| multicast_if \| pktoptions \| unblock_source}`. 81 option names are advertised, and the advertised sets are now IDENTICAL to the pinned OTP's rather than merely non-conflicting (`comm` empty in both directions). `socket:supports(options)` still omits the 37 names the pinned OTP itself reports unsupported, so its list is shorter than OTP's 118. What remains at this row is the modern `{sctp, ...}` level, which has NO ORACLE on the pinned toolchain: that build is compiled without `HAVE_SCTP`, never registers `optLevelSCTP`, and answers the same structured error DREAM does for every `{sctp, _}` name. `setopt_native/3`, `getopt_native/3`, `bind/3`, `peeloff/2`, `socknames/2`, and `peernames/2` are still not intercepted and raise `error:notsup` from `prim_socket.erl`'s stub. | Every named family from the previous row is closed and differential-locked in `dream_socket_modern_ops_diff`: `ioctl/2,3,4` with its request and flag capability tables, `open/1,2` fd adoption with `{socket, domain}`, `{socket, acceptconn}` and `{otp, fd}`, `sendv/3`, `sendmmsg/4`, stream `sendmsg`/`recvmsg`, the IPv4 receive-ancillary controls with live cmsg decode and encode, and the nine IPv6 protocol toggles. Two of the row's entries did not survive contact: `{socket, type}` already worked, and "timeouts" was not a gap at all, because OTP refuses `{socket, rcvtimeo}` and `{socket, sndtimeo}` itself (esock owns its own timing). Closing the rest is the same table-driven work, measured against live OTP the same way. The structured IPv4 group is differential-locked in `dream_socket_ip_structured_opts_diff` (17 probes, byte-identical). Closing `{sctp, _}` is gated on a pinned Erlang rebuilt with lksctp-tools, the same prerequisite as the `gen_sctp` row. |
| `gen_sctp` address-bearing options and `connectx_init` | `dreamvm-bif-inet` | The classic module is hosted natively: open, listen, blocking `connect` on the `comm_up` notification, `connect_init`, send, receive, `eof`, `abort`, `peeloff`, notification decoding, the active `{sctp, ...}` message, and the scalar and fixed-layout `sctp_*` options were measured to match OTP 29.0.5 on a host whose pinned OTP could open an SCTP socket. That is not the current development host: `netinet/sctp.h` and `libsctp` are absent there, so the pinned build's classic inet driver answers `{error, eprotonosupport}` to every open and `dream_gen_sctp_diff` skips with a notice instead of comparing. The kernel hosts SCTP and DREAM uses it; only the oracle is missing. Installing `lksctp-tools` and rebuilding the pinned Erlang restores the comparison. `sctp_primary_addr`, `sctp_set_peer_primary_addr`, `sctp_peer_addr_params`, `sctp_status`, and `sctp_get_peer_addr_info` answer `{error, einval}`, and `connectx_init/3,4,5` answers `{error, enotsup}`. | The five options embed a `sockaddr_storage` under a `packed, aligned(4)` attribute whose offsets DREAM does not reproduce; a mis-encoded value would be accepted by the kernel while meaning something else, so they refuse loudly. `connectx_init` needs `sctp_connectx(3)`, a libsctp helper with no `socket(2)` equivalent. Close them with live-association differentials. |
| Remaining BIF provider and error behavior differ | `dreamvm-bif-erlang` / `dreamvm-interp` | Remaining `erlang` calls can omit a cause, blame another argument, or lose the original BIF frame. Native code coverage queries report unsupported because `code:coverage_support/0` returns false, `code:set_coverage_mode/1` and `code:get_coverage_mode/0,1` validate the mode and return `none` without persisting coverage state, and `code:get_coverage/2` and `code:reset_coverage/1` always raise `badarg`; `code:get_debug_info/1` still has no provider. Regex compile diagnostics retain their engine difference. | Committed rendered-error controls cover packet and system-flag discriminator causes, atomics option and size errors, and the existing metadata cases. The same controls cover spawn-option and trace causes and hibernate/resume BIF frames using the original upstream argument cases. Public `port_control/3` errors preserve the original argument frame and OTP formatter metadata; its private primitive returns the raw `badarg` sentinel. Local counters semantics are differential-locked separately. Self code checks validate the module and inspect the same retained old-code frames for synchronous and asynchronous requests. A loaded module compiled with pinned `+debug_info +beam_debug_info` returns line maps with frame size, variable sources and calls from OTP's `code:get_debug_info/1`; DREAM raises `undefined`. A module without the retained table returns `none` on OTP, which also needs qualification. These are loaded `DbgB` facts, distinct from the `Dbgi` compiler-backend payload. Actual-peer cases need their real peers; coverage/debug providers and regex diagnostics need their backend contracts, not a formatter exemption. See backlog for native coverage substrate design. |
| `erts_debug:size_shared/1` has no provider | `dreamvm-bif-erlang` / `dreamvm-term` | The loaded OTP wrapper raises `undef`; unique semantic sizing with literal exclusion remains unimplemented. `flat_size/1` counts copied words through the original borrowed graph, including repeated-child multiplicity, literals, binary provenance and VM-local map geometry. | Unique sizing additionally needs object visitation, literal exclusion, flat-map key-tuple provenance and merged HAMT node identity across related map versions. Existing binary lease and window identities provide their source authority. Copied-word counts and physical C1 allocation sizes are different quantities from unique semantic size. See the [term scope](../crates/dreamvm-term.md#unique-semantic-size-observation). |
| Late debugger enablement and load-time instrumentation snapshots | `dreamvm-interp` / `dreamvm-bif-erlang` | Selected `erl_debugger:supported/0` follows the VM's exact `+D` boot flag, but `erts_debug:set_internal_state(debugger_support, true)` does not yet enable the debugger after boot. DREAM does not retain OTP's per-module instrumentation snapshot, so a module loaded before late enablement cannot produce OTP's `{error, {unsupported, Module}}` breakpoint verdict. | OTP `erl_bif_info.c::erts_debug_set_internal_state_2` enables the flag dynamically and `emu_load.c` snapshots `erts_debugger_flags` into each loaded code header. Close this with a selected internal-state transaction plus code-generation metadata, then compare before/after-load breakpoint verdicts. |
| Elixir `fprof` full-suite qualification remains incomplete | `dreamvm-interp` / `dreamvm-trace` | Public evaluated-expression, script, callers and both sort task modes pass the original MapSet count and nonnegative accounting assertions against paired pinned OTP controls, without negative-counter diagnostics. The complete upstream ExUnit helper remains unqualified, so its recorded corpus failures are unchanged. | Local BEAM and synchronous native returns identify their original caller, and the Enum/MapSet per-MFA call and return-to counts agree. Complete trace-stream parity and custom tracer retry chronology remain unqualified. Built-in Port call and terminal clocks preserve the qualified file stream order. |
| `call_memory` allocation quantity is incomplete for binary and cold construction | `dreamvm-gc` / `dreamvm-term` | Selected call-memory marks read the sole monotonic process-heap counter. Committed tuple, cons, canonical identity and normalized boxed-integer construction and fresh imports contribute semantic BEAM word costs; preparation, refusal, reused coordinates, module literals and GC relocation do not. The real tprof probe now matches pinned OTP for direct tuple/cons allocation as well as call counts. Direct binary construction and remaining cold classes still need their semantic allocation costs. | Finish costs at the existing admitted build and import seams, using operation provenance for fresh carriers, shared windows and representation-only sources. Physical C1 storage or descriptor sizes cannot stand in for OTP allocation words. Keep the existing pinned `profile.tprof_test` cases as evidence for BIF allocation, rather than treating the earlier zero-counter mechanism as current. |
| File trace-port support is non-wrapping | `dreamvm-port` / `dreamvm-sched` | `dbg:trace_port(file, Name)` writes OTP frames to a regular file. Flush acknowledges prior output, close releases the descriptor, and `dbg` reads the resulting events. Explicit Mix `--trace-to-file` produces the expected call counts without negative-counter diagnostics. | Writes are synchronous and flush does not promise filesystem durability. Wrapped commands raise `badarg`; special files are refused. A direct wrapped-output control confirms that pinned OTP rotates after writing the complete frame which reaches the size limit, retaining an empty current file after an exact-boundary rotation. Size and timer rotation must share the original file Port's output, failure and close ordering, as in `trace_file_drv.c`; accepting the wrapped command alone is insufficient. Port trace-delivered cutoffs, custom callback retry chronology and complete trace-stream parity remain unqualified. |
| Healed-partition hand-back in the distributed application controller | `dreamvm-sched` `dreamvm_dist_ac.erl` | DREAM's `{nodeup,_}` clause reconciles a healed partition by handing the application back; real OTP `dist_ac` has no `nodeup` clause and deliberately does not. | An additive-looking behaviour that pure-BEAM code can observe, so it needs either removal or an explicit intentional-deviation entry. Not yet provable either way here: `ClusterLab` cannot sever a link without the seed dialer redialing, so a true partition/heal differential is unbuildable against the current harness. The harness gap is the first thing to close. |
| Embedded OTP has no readable physical installation tree | `dreamvm-cli` / `dreamvm-interp` / `dreamvm-code-server` embedded archive | CLI startup now retains its selected installation root in the original VM init metadata, and `code:root_dir/0`, `code:lib_dir/0`, and the init root argument stay consistent across code-path prepends. An embedded runtime still names the virtual `/__dream_embedded_otp__` archive, not an on-disk `erts-<vsn>` tree. Hosts that omit installation metadata also retain the existing code-path-derived fallback, which does not establish a fixed installation root. | `mix release` with `include_erts` copies files out of the reported installation, so CLI root stability alone does not qualify that consumer. The readable runtime-tree decision and metadata-absent host startup remain open. Raw explicit `-root` precedence also needs compatibility-launcher versus sole-root release-entry qualification; fixed selected-source metadata does not settle that argument boundary. Historical release failures need fresh qualification after those boundaries are complete. |
| A `?CT_PEER()` peer lacks the ERTS-preloaded processes and `standard_error` writer pair | `dreamvm-cli` boot composition | The actual distribution subtree now registers `net_sup`, `auth`, and `erl_epmd` around the native `net_kernel` child. Remaining differences are `erl_prim_loader` and `erts_code_purger`, replaced by DREAM's own code server; `inet_gethost_native` and `inet_gethost_native_sup`, whose resolver work DREAM performs natively; and `standard_error_sup` and `standard_error_writer`, where DREAM registers one native io server. | `dream_ct_peer_diff::peer_registers_the_same_kernel_processes_as_otp` derives the required names from the pinned OTP peer and tolerates only these remaining boundaries. It also pins the peer executable to the build under test through the launcher's compatibility-command path. |
| Historical pre-C1 interpreted Erlang ran 15-65x slower than C BEAM, worst on `io_lib:format` | `dreamvm-interp` `run_slot` / `dispatch_resolved_mfa`, `dreamvm-term` register and heap churn | Historical pre-C1 evidence, not a current profile. Measured as instructions:u per operation on both VMs from the same fixture, release, P-core pinned, boot removed by a two-point slope: `io_lib:format("~s", ["hello world"])` 65x, `persistent_term:get/1` 33x, `ets:lookup/2` 19x, `lists:reverse/1` over 100 elements 16x. A fully-qualified `M:f/1` loop into ordinary Erlang is NOT in that set: the JIT compiles it and it costs 172 instructions an iteration, faster in wall terms than OTP. The gap concentrates in two places. Calls that reach a BIF or an interpreter intercept pay the MFA funnel (`dispatch_resolved_mfa` is 9-13% of the `ets:lookup` and `persistent_term:get` profiles). Everything else is term and heap churn: `Region::bump` plus `drop_word` are 17.5% of the `io_lib:format` profile, and `drop_word` is reached mostly from `store_register`, so every register write drops the old term and clones the new one where C BEAM copies a word. | This subsumes the earlier "synchronous `logger_std_h` write is ~65x slower" row, which attributed the cost to the logger write path; it is not there. Three costs have been removed so far, each measured as instructions:u with three runs a side and under 0.03% spread: two `String` allocations per external call in the BIF-table probe (-16.4% on external-call-bound code), an O(n) function-list scan per JIT-hooked local call (-5.6% on `io_lib:format`), and the ordered intercept chain now skipped for modules no arm can claim (-9.5% on `ets:lookup`, -2.9% on `persistent_term:get`, -1.6% on `io_lib:format`). Cumulative on this lane: `io_lib:format` -7.1%, `ets:lookup` -9.5%. C1 removed the per-register owning-term drop and clone mechanism. These profiles preserve the historical cause; current tagged-word validation, allocation and resident costs require current measurements and do not authorize restoring the retired representation. Raising the per-slot reduction budget five-fold moves none of these rows, so per-slot scheduler overhead is not part of this gap in a single-process VM. |
| Remaining canonical apply and BIF body reduction audit | `dreamvm-bif-erlang` / `dreamvm-interp` | Apply wrappers and remaining higher or dynamic body declarations need their source-owned accounting audit. Declared cost alone does not establish OTP work, and fixed-entry normalization must not erase a body's explicit work receipt. Dictionary bodies and light/heavy entry controls now agree with pinned OTP, including saved-call recording; native deoptimization leaves an unexecuted external call unpaid for its original dispatcher. | `dream_reduction_model_diff` pins the original call model, dictionary direct/fun/variable-apply routes, fixed-entry and send forms, saved-call readouts, and clock, checksum and timer bodies. Native slot-boundary controls compare actual default native execution with the interpreter. Preserve each body's explicit OTP work, the original caller and once-only receipts, allocation/refusal and GC when closing the remaining bodies. These semantic counts are separate from throughput recovery. |
| Large-map deterministic encoding needs current qualification | `dreamvm-term` semantic comparison and map traversal | The historical `binary_SUITE:t2b_deterministic` failure profiled an identity-keyed `imbl` walk repeated during comparison. The [ordered-walk run](../perf/runs/binary-suite-ordered-hamt-walk-2026-08-20.md) records that defect's correction and a passing original case on the former runtime. The selected term crate no longer uses that map backend, so the old profile does not diagnose current traversal. | Qualify the original full-cardinality case on the selected runtime before claiming current completion. Keep throughput investigation with the [performance plan](../plans/otp-performance-gap-closure.md); preserve deterministic output and result assertions. Historical timings and removed symbols are not evidence about current complexity. |
| Asking a sibling scheduler about a process costs a round trip where OTP reads the record in place | `dreamvm-sched` cross-scheduler coordination transport, `dreamvm-process` per-scheduler process tables | `process_info(P, K)` for a `P` homed on another scheduler is a request signal to that scheduler and a reply signal back, two thread wakeups, measured at 7 us against OTP 29.0.5's 0 to 1 us at `+S 8`. OTP mostly does not send a signal at all: `erl_bif_info.c::process_info_bif` calls `erts_try_lock_sig_free_proc(pid, locks, &state)` for a target other than self, and on success reads the target with `erts_process_info` on the caller's own thread. It falls back to `erts_proc_sig_send_process_info_request` plus `ERTS_BIF_PREP_TRAP1(erts_await_result)` only when the try lock is busy, or the target is exiting or flushing signals. A parked target takes the in-place path, which is why OTP charges the same for a local and a remote target. | This is the residual after the round trip itself was fixed (it used to cost 2078 us because the resolved trap was not polled until some later slot). What is left is architectural, not a stall: DREAM gives each scheduler private process records, so there is nothing for a sibling to lock and read. Closing it means a node-wide readable view of the layer-6 process record, which is a term-ownership and residency decision rather than a scheduler one, and it should not be attempted without one. The old `is_process_alive/1` shared-live-set timing is not a selected-boundary precedent: selected liveness now takes the OTP-ordered request and caller-ingress reply path, so that legacy measurement needs a separate rebaseline. Pinned meanwhile by `dreamvm-sched/tests/cross_sched_process_info_resume.rs`, which proves that a sibling reply resumes the requester in the same scheduler slot without relying on a wall-time comparison. |
| The io-protocol read path is at least 30 times slower than C BEAM | `dreamvm-bif-erlang` io request handling, `dreamvm-interp` | Measured on `io_proto_SUITE`'s `unicode_options_gen`, which drives `io:get_line/2` and `io:get_chars/3` with `read_ahead` over 9 KB files in seven unicode encodings. C BEAM finishes all 84 read iterations in **7.98 seconds**; DREAM was still running after **four minutes**, having completed 16 of 84, progressing in order and still on the smallest chunk sizes while OTP had already reached chunk 8193. `perf` on the two busy scheduler threads names `dreamvm_interp::peek_int_operand`, `dreamvm_term::arena_kernel::Region::relocate_live_boxes_to`, `copy_tree_word` and the allocator: a running BEAM program doing GC and interpreter work, not a stall. | Found while disproving a wedge. The abort DREAM reports is `driver wedged after the run queue drained` and a process parked in `done/1` with `mbox=2`, which reads as a lost wakeup and is not one: the two scheduler threads were in state `R` at 100 percent CPU with RSS flat, and the parked process is legitimately waiting on reader processes that are still working. The case sets its own `ct:timetrap({minutes, 30})`, so Common Test never kills it and the harness `budget_secs` is what ends the suite. That makes this a quantified throughput target (7.98 seconds against minutes) rather than a liveness defect, and it is a plausible contributor wherever a suite reading through the io protocol looks like it hangs. |
| Message match-spec association removal is unqualified | `dreamvm-trace`, `dreamvm-sched` | Send and receive patterns filter actual events through the TRACE evaluator. Supported send bodies include messages, silent, process dump, ordinary flag actions, and default-session tracer changes to a local process or built-in `erl_tracer` process State. The triggering event uses the changed destination. Receive patterns reject process-dependent trace-changing actions at installation. | Actions that remove the originating trace association during its own event evaluation remain unqualified and fail explicitly rather than publishing to a stale destination. Broader action, custom tracer State, and removal behavior require focused source-backed differentials. |
| `trace_bif_SUITE:trace_on_and_off` burns two cores for over twenty minutes | `dreamvm-trace` | The case body is five `trace/3` calls. It is alive and progressing rather than wedged, confirmed by sampling `/proc` rather than by inference. The likely cause is the dummy session's `{'_', '_', '_'}` wildcard forcing the slow call path. | This is why `trace_bif_SUITE` has no verified verdict yet, and it is a throughput question rather than a correctness one, which wants different work from the rows around it. |
| `max_heap_size` collection geometry and cadence differ from OTP | `dreamvm-sched` run-loop enforcement, `dreamvm-gc` sizing | Running and parked on-heap Full checks charge occupied direct words, unused original young and old block space, and a prospective young block. The reconstructed parked-list control under an 8192-word limit agrees with pinned OTP: a 1000-word list survives and the 3000-, 4000-, 6000- and 8000-word cases are killed. Minor checks include the original mature prefix, potential old block and unused young interval, with normalized boxed-integer occupancy counted once per descriptor. Prepared Sequence groups check capacity before publication, and successful Full collections size the running allocation cap from the original occupied generations. The original discarded small-list and boxed-boundary churn controls under a 4096-word limit agree with pinned OTP. Received large maps retain their admitted binary shell across immediate-key updates and collection; the original shared-binary control now agrees with pinned OTP on header identity and young/old binary-heap charges. The original parked-mailbox control under an 8192-word limit now agrees with pinned OTP: fifteen on-heap messages survive, thirty are killed, and thirty off-heap messages survive. Ordinary nonliteral message graphs of cons cells and nonempty tuples with immediate leaves copy each incoming edge independently, including repeated selected roots, through both direct and cross-home Owned delivery. Repeated dynamic boxed-integer and finite-float edges copy independently through ordinary delivery and generated Port monitor-DOWN messages. Their complete numeric GC-info rows agree with pinned OTP at adjacent strict-fit boundaries. Ordinary reference and external PID/Port/reference edges also copy independently through the same Message plan, including mixed reference/float graphs. Their complete copied-word and heap/fragment rows agree with pinned OTP. Internal PID/Port values remain zero-word immediates across repeated edges and independent spawn/self or Port-list producers; boxed identities retain physical same-word semantics. Generated recipes expand actual role and node occurrences before original import; Ordinary builders preserve aliases. Existing mailbox differentials also cover flood behavior, allocation reservation independent of physical mailbox storage, and exact off-heap exclusion. Collections subtract direct graph words reachable exclusively from verified message and live sequence-trace-label roots; optional shared-binary accounting separately excludes their exclusive payload. | Remaining cold and literal Message copy and fit, trace-label literal copying, off-heap lifetime, pressure and mode transitions, Full deferred-growth and remaining frame-layout compatibility, remaining cold and literal occupancy, arithmetic heap-fragment placement, and ordinary-builder capacity freshness. A refused Minor attempt must enforce its original charge before Full fallback, and a limit kill must not invent GC-end traces or completed-collection accounting. Keep the process-owned live-data and small/boxed churn controls beside the mailbox and shared-binary laws. Preserve executed-GC reply and kill ordering. Ordinary running and parked BEAM collection now admits before copying: a max-heap kill preserves collection-start and `gc_max_heap_size`, omits end, and leaves completed accounting unchanged. Its frozen routes and marks survive publication retry without source mutation; target exit precedes the original request reply. Running PostDispatch retains its original slot result and post-effect through the same mark/trace admission, including first-Minor refusal and fatal cancellation without completed accounting. The original running allocation-loop trace-info and collection-tag probes agree with pinned OTP on their complete event-field and collection-tag observations. Those controls do not establish running max-heap refusal ordering. The explicit Minor request with a retained 3000-word list and an 8192-word limit agrees with the unchanged pinned fallback/refusal oracle and remains an active regression. The adjacent bytecode and send-first message controls qualify the selected no-frame-pointer native JIT reservation and strict message-copy fit. These bounded cases do not establish complete geometry or cadence parity. GC-info and trace `recent_size` now project the original direct mature prefix rather than total young occupancy; normalized boxed-integer, finite-float and ordinary identity-shell age and placement words are included, while other boxed-cold and literal geometry remains unqualified. Message-fragment words now project separately into `mbuf_size`, with contiguous words in `heap_size`; actual collection incorporates them before publishing the mature prefix. Remote introspection constructs replies outside the target heap. Both before-query and send-first message-fit controls agree with pinned OTP, and the idle-target limit control survives its GC-info query without response allocation pressuring the target. The parked-list correction does not qualify the remaining geometry or allocation quantities. |
| Selected native call tracing and profiling require differential qualification | `dreamvm-interp`, `dreamvm-jit-cranelift` | Historical pre-C1 inline and leaf hooks belonged to the retired native product. The current selected integer product declines nomination under active call tracing or profiling and observes the original code epoch, including the trace-pattern barrier. Native interrupts reconstruct ordinary bytecode state rather than continuing under a refreshed policy. | The historical dynamic `Apply` / `ApplyLast` omission was fixed by its ordinary call-entry seam and differential fixture. Retired inline controls are not current reproduction instructions. Current selected native activation and policy-transition coverage must be qualified against pinned OTP before this obligation is closed; source guards alone do not establish trace parity. |
| Optional custom meta callback ABI remains unclaimed | `dreamvm-interp`, `dreamvm-sched` | Canonical meta patterns emit independently of ordinary call flags and read back their tracer and source. Custom modules use the mandatory `enabled/3` and `trace/5` callbacks. The optional meta callback ABI differs in OTP's call probe and has no accepted DREAM compatibility proof. | The real-BEAM deferred-meta and custom Rustler tracer differentials cover the mandatory surface, including retained State and status removal. Qualify the optional ABI against pinned OTP source before extending that contract. |
| An intercepted MFA's `call` event is delivered after events its own body produced | `dreamvm-interp` `intercept_call_entry_trace` | Which arm of the ordered intercept chain claims an MFA is only decidable by running it, so the chain's CLOSING seam is the default emit point for the `call` event: everything it reports comes from the pre-chain snapshot and is exact, but it reaches the tracer after anything the body delivered, where OTP's export-entry breakpoint fires first. An arm that needs the other order now takes it: `commit_intercept_call_event` delivers the event at the arm's own claim point, where the claim is already decided and no predicate is duplicated. `erlang:send/2,3` to a port uses it, and so does `erlang:apply/2,3`, whose body re-enters the dispatch funnel for its target and so published the TARGET's `call` event first. What is left is the arms that have not been shown either way. | The cost of deciding every claim up front was measured and rejected: a `claims`/`run` split of ~30 arms founders on the third of them whose claim is not a function of `(M, F, A)` but of the argument registers and VM state (`process_info` needs a live-pid target and a servable key, `apply/2` an external closure in `X[0]`, `monitor/2` a wired port table, `heart` a `whereis`, `runtime_bif` the resolved caller plus prepared code), so a claim pass would have to repeat or forward those lookups. Buffering the body's deliveries and flushing them after the event was the cheaper alternative and is unsound: the call event only ever lands in the TRACER's mailbox, so a sound buffer has to hold every delivery into that mailbox, payloads included, because OTP's `do_send` traces before it queues and delaying only the trace event inverts that pair whenever the tracer is also the receiver. Delivering at the claim point moves nothing and inverts nothing. The remaining risk is an arm that delivers without committing, so it is enforced rather than remembered: a debug build counts intercept calls whose event is still owed and asserts in `route_trace_event_with_prepared_nif` that none is, which makes any such arm fail the suite instead of reordering silently. The `apply` pair is what it found: a `dbg:p(all, [call])` probe tripped it on a path no assertion covered. The 3500-test `dreamvm-interp` / `-trace` / `-bif-erlang` / `-port` sweep and the full workspace run are clean under it once those arms commit, which is evidence about the paths those tests reach, not a proof over all ~30 arms. `dream_intercept_send_trace_diff` pins the send arm's interleaving; `dream_intercept_profile_charge_diff` and `dream_native_dispatch_trace_diff` pin the charging and count halves. |
| Selective receive marker optimization (`recv_marker_*`) is a no-op | `dreamvm-interp` / `dreamvm-process` | BEAM emits `recv_marker_reserve`, `recv_marker_bind`, `recv_marker_use`, and `recv_marker_clear` instructions to optimize selective receives (e.g. `gen_server:call` monitoring refs). DREAM treats them as no-ops in `crates/dreamvm-interp/src/lib.rs` (`op_recv_marker_*`). The receive still completes correctly, but scans the full mailbox rather than skipping messages older than the marker. | Preserves semantic receive correctness. To match OTP receive throughput on deep mailboxes, implement the 4-slot marker cursor array on `dreamvm-process::Inbox` (`crates/dreamvm-process/src/inbox.rs`) tracked in `docs/process/backlog.md`. |
| `erlang:system_info/1` complex introspection keys (Step 2) remain unimplemented | `dreamvm-bif-erlang` / `dreamvm-process` / `dreamvm-sched` | Step 1 resolved pure static, VM-configuration, and platform-specific keys (`compat_rel`, `schedulers_total/active`, `constant_pool_support`, `beam_jump_table`, `literal_test`, `break_ignored`, `eager_check_io`, `halt_flush_timeout`, `modified_timing_level`, `hipe_architecture`, `ets_realloc_moves`, `message_queue_data`, `delayed_node_table_gc`, `tolerant_timeofday`, `multi_scheduling_blockers`, `normal_multi_scheduling_blockers`, `taints`, `ultrasparc_*`). The remaining complex introspection keys still raise `RustPanic`: `allocator`, `dist`, `heap_sizes`, `instruction_counts`, `loaded`, `procs`, `sequential_tracer` (direct BIF path), `all_schedulers_state`, `check_io`, `compile_info`, `cpu_quota`, `decentralized_counter_groups_map`, `dist_ctrl`, `embedded_3pps`, `emu_args`, `ethread_info`, `ethread_used_tse`, `io_thread`, `max_integer`, `port_tasks`, `reader_groups_map`, `schedulers_state`, `scheduling_statistics`, `snifs`, `thread_progress`, `total_scheduling_statistics`, `update_cpu_info`, and tuple forms `{internal_cpu_topology, _}` / `{memory_checker, _}`. | Incremental implementation matching OTP `erl_bif_info.c` tracked in `docs/process/backlog.md`. |
| Built-in NIF resource emulations use `ResourceRef` rather than `MagicPayload` references | `dreamvm-resources`, `dreamvm-term`, `dreamvm-etf` | While Rustler NIF resources (`ResourceArc<T>`), `atomics`, `counters`, and `persistent_term` use `MagicPayload`-backed references (`Term::Ref` with `is_reference/1 == true`), built-in emulations (`prim_buffer`, `prim_file`, `prim_socket`, `prim_tty`, `zlib`, and `crypto` state handles) still allocate `Term::ResourceRef`. As a result, `term_to_string` renders `#Resource<type_name>` instead of `#Ref<0.c1.c2.c3>`, and `erlang:term_to_binary/1` and `erlang:ref_to_list/1` reject `ResourceRef` with `error:badarg` where OTP serializes or formats the magic reference. | Migration of the remaining built-in resource emulations to `MagicPayload` variants is tracked in `docs/process/backlog.md`. |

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
| Exact numeric value of large-map `erts_internal:map_next/3` paths | `dreamvm-bif-maps`, `dreamvm-term` | Large-map paths decode packed child indices against DREAM's canonical routing-hash trie. Negative Small paths use their unsigned immediate payload; negative boxed paths raise `badarg`. The map owner supplies bounded hashing, ordering and path selection under the original retained roots. OTP's private hash bits and raw numeric path sequence are not portable between VM implementations. Public `maps` iterators round-trip their own paths; hand-authored paths can select different associations or fail against different trie geometry. See the [map scope](../crates/dreamvm-bif-maps.md#resident-map-boundary) for supported behavior. |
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
- Ephemeral mid-turn GC status: OTP's `process_info(Pid, status)` can observe
  `garbage_collecting` concurrently while `ERTS_PSFLG_GC` is active. In DREAM,
  garbage collection executes synchronously within a single scheduler turn
  while holding exclusive resident slot access, so concurrent callers do not
  observe a mid-collection `garbage_collecting` window unless GC yields across
  turns.
- Undefined map and ETS iteration order, including the exact sequence of a
  valid `digraph_utils:topsort/1` result. The `sofs:family_to_digraph/2`
  documentation example reaches that boundary; its original failed verdict
  remains recorded. See the [upstream footgun](../process/upstream-footguns.md#graph-traversal-order).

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

- Atom-table cap exhaustion raises catchable `error:system_limit` rather than
  aborting the emulator. When dynamic atom creation (`list_to_atom/1`,
  `binary_to_atom/1,2`, `binary_to_term/1,2`) would push the table past the `+t`
  limit, pinned OTP 29.0.5 terminates the entire emulator via `erts_exit`
  (`erts/emulator/beam/index.c::index_put_entry`), writing a crash dump and killing
  every process on the node. DREAM checks the atom-table cap first and returns
  `AtomTableError::CapExceeded` (`crates/dreamvm-atom-table/src/lib.rs:216-223`),
  which runtime callers translate into a catchable `error:system_limit`
  in the creating process (or `DistError::AtomCapExceeded` connection drop on
  inbound distribution decode) while the VM and all sibling processes keep
  running. This choice reflects DREAM's resilience posture
  (`docs/stewardship/resilience.md`, `docs/crates/dreamvm-atom-table.md:60-64`) and
  the multi-VM model where aborting the OS process would tear down unrelated
  in-process VMs and host services. Pinned by unit tests in
  `crates/dreamvm-atom-table/src/lib.rs` (`cap_exceeded_returns_error`) and
  distribution tests in `crates/dreamvm-distribution/src/router.rs`.

- `dreamvm_net_kernel` answers unhandled `gen_server` calls with `{error, unsupported}`
  immediately instead of timing out. OTP's `net_kernel` handles its known request
  tuples and answers everything else with `{noreply, State}`
  (`lib/kernel/src/net_kernel.erl:1341-1342`), so a caller using
  `gen_server:call(net_kernel, UnknownReq)` blocks until its call timeout
  (default 5000 ms) and exits `{timeout, {gen_server, call, ...}}`. DREAM's
  `dreamvm_net_kernel` surrogate answers unhandled calls with
  `{reply, {error, unsupported}, State}` (`dreamvm_net_kernel.erl:135-136`)
  immediately, failing fast on unsupported distribution control requests rather
  than freezing the caller for 5 seconds. Documented in
  `crates/dreamvm-sched/sources/dreamvm_net_kernel.erl:35` and exercised in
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
