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

> **Two intentional deviations**, both where OTP crashes rather than answering.
> `socket:ioctl(S, sifflags, _, Flags)` with a flag map OTP cannot encode
> segfaults OTP 29.0.5; DREAM returns the `{error, {invalid, {ioctl_flag, _}}}`
> that OTP's own encoder built and stays up. `ssl:update_keys/2` on a TLS 1.2 socket: OTP
> 29.0.5 crashes the caller (no version guard; a gen_statem exit) even though
> the BIF is documented TLS-1.3-only. DREAM returns a clean
> `{error, not_supported}` and keeps the connection usable, favouring
> resilience over bug-for-bug replication of an upstream crash. The deviation
> is differential-locked
> (`ssl_update_keys_diff::update_keys_tls12_dream_declines_gracefully_where_otp_crashes`),
> recorded in `upstream-issues.md`, and reversible pre-1.0. See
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

The stock `dreamvm` CLI defaults to `unsafe-jit`, the arena, jemalloc, and the
embedded OTP/Elixir bundle. The curated C backends are different: ADRs 0026 and
0027 deliberately keep `c-openssl` and `c-pcre2` default-off, and
[ADR 0045](../decisions/0045-cli-c-backend-forwarding.md) forwards them to the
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
| `erlang:hibernate/3` cannot resume into a BIF | `dreamvm-interp` | `resolve_hibernate3` resolves `Module:Function/Arity` through the module table only, so any MFA whose implementation is a BIF rather than loaded bytecode resolves to `undef`. OTP resolves the hibernate MFA the same way `apply/3` does, which finds BIFs. Measured on `erlang:hibernate(erlang, error, [dont_wake_me])` followed by a send: OTP exits the woken process with `dont_wake_me`; DREAM exits it with `{undef, [{erlang, error, [dont_wake_me], []} \| _]}`. Where `erlang.beam` is loaded, the module table finds the module's BIF STUB instead and the process exits `{undefined, [{erlang, nif_error, [undefined], _} \| _]}` — a second wrong answer from the same cause. | The resume point is an instruction pointer into a module, and a BIF has none, so closing this means giving the hibernate continuation the same BIF arm `apply/3` has rather than widening the lookup. Reached by `ets_SUITE:evil_rename`, which hibernates 15 000 processes into `erlang:error/1` and wakes them. |
| A `.beam` DREAM compiled from a regex literal does not load on C BEAM | `dreamvm-bif-erlang` | `re:compile/2` with `export` is a documented *cross-VM* serialisation: the `{re_exported_pattern, Header, Source, Opts, Encoded}` tuple exists so a pattern compiled on one node can be rebuilt on another. C BEAM fills it with a 14-byte header and a 1268-byte encoded blob; DREAM, not being PCRE2-backed, leaves both binaries empty and carries the source instead. DREAM's own `re:import/1` recompiles from that source, so the shape round-trips within DREAM and **nothing on a single engine notices** — both diagonal cells of the compile-engine/run-engine matrix pass. C BEAM's `re:import/1` rejects it: `** (ArgumentError) 1st argument: not an exported regular expression`. | Reached by `~r"..."` in ordinary Elixir — found through Phoenix's `Endpoint.Supervisor.build_url/2`, whose `~r"[^:]:\d"` is compiled into the module. The crate comment already records the empty binaries as a deliberate consequence of not being PCRE2-backed; what is new is the cross-engine consequence. Worth checking whether OTP's `re:import/1` will accept a well-formed header and recompile from `Source` — the export tuple carries the source precisely so a foreign node can rebuild against its local PCRE — in which case emitting a valid header is the whole fix. Found by running one crossed cell by hand; no corpus tier covers that direction today. |
| An application master's group leader is a dead pid, so writing through it hangs | `dreamvm-cli` boot ordering | `application_master:init/3` freezes its relay target once, at start: it keeps the `init` ATOM only when `group_leader() == whereis(init)`, and OTP relies on that branch — `relay_to_group_leader/2` then resolves `whereis(user)` per request. DREAM registers its `init` stub in `register_kernel_io_processes`, which runs AFTER `run_start_apps`, so at every application master's start `whereis(init)` is `undefined`, the comparison is false, and the master freezes whatever early boot pid was its group leader. Those pids are dead by the time anyone writes; the send succeeds silently and no `{io_reply, _}` ever comes. | Measured: `io:format(GL, "hello~n", [])` where `GL` is `kernel_sup`'s group leader returns `ok` on OTP and never returns on DREAM, for a perfectly valid format string. Any code whose group leader is its application master hangs on its first write; most code escapes only by writing to `user` directly. The fix is boot ORDERING rather than io — register the `init` sink before the application controller starts — and `dreamvm_user_io:init_sink_loop/0` already relays to `user`, so the sink is ready to be the target. Owner `crates/dreamvm-cli/src/daemon_cmd.rs`; the eight `{dev=application_master}` rows in `dream_io_device_error_info_diff.rs` are the standing evidence. |
| `io:format/2` through a self group leader writes to stdout where OTP raises `calling_self` | `dreamvm-bif-erlang` | OTP's `execute_request(Pid, _, ErrorTag) when Pid =:= self()` refuses the request for ANY device resolving to the caller, including the default-output path through `group_leader()`. DREAM's `resolve_gl_device` fast-paths a group leader equal to the caller straight to host stdout, so the write lands and answers `ok`. | Every EXPLICIT device form (`io:put_chars/2`, `io:format/3`, `io:fwrite/3`) already answers `calling_self` via `io_device_precheck`; only the group-leader form is left. Closing it means separating "no group leader recorded" from "group leader is explicitly self" in `resolve_gl_device`, which is why it was not folded into the precheck: DREAM leaves `group_leader` unset on many processes and the two states currently collapse to the same stdout fast path. Evidence: the `{gl=self}` row in `dream_io_device_error_info_diff.rs`. |
| A second concurrent passive receive on one descriptor is not refused | `dreamvm-bif-inet` | OTP's inet driver holds a single outstanding asynchronous operation per descriptor (`INET_MAX_ASYNC 1`, `erts/emulator/drivers/common/inet_drv.c`): `enq_async` fails for the second and `tcp_inet_ctl` / `packet_inet_ctl` answer `{error, ealready}` at once. DREAM serializes concurrent passive receivers on the socket's async mutex instead, so the second parks until the first finishes, indefinitely when the first has no timeout. Measured on both engines: `{error, ealready}` against `{error, timeout}` for `gen_tcp:recv/3` and `gen_udp:recv/3` alike. | A property of the shared descriptor, not of any one receive path, which is why it is one row rather than a per-BIF fix: closing it means modelling the descriptor's async-operation slot across TCP, UDP, and SCTP together. `gen_tcp:accept` is exempt and both engines agree there, because OTP tracks multiple acceptors in a separate queue. Pinned rather than hidden: `dream_inet_close_recv_diff` asserts both engines' answers for two receives parked on one UDP socket, so this row's closure makes that assertion fail and point back here. |
| Long native bodies that still do not yield | `dreamvm-interp` / `dreamvm-jit-cranelift` / `dreamvm-bif-maps` | The module parse-and-lower loop in the `finish_loading` BIF, the fused comprehension filter scan in the JIT shim, and `maps:from_list/1`, `maps:from_keys/2`, `maps:keys/1`, and `maps:values/1` all run to completion in one uninterrupted native body. A long input stalls every other process on that scheduler, which is scheduler-visible behaviour. | The same class `length/1` was, and the seam it needed now exists: the gc_bif and plain-BIF opcode paths carry a destination register and failure label through a `YieldingBifContinuation`, so these are consumers of a built mechanism rather than new substrate. Close each with a fairness differential proving a co-scheduled process makes progress. The four maps entries are measurable directly rather than only by fairness: `erlang:trace(P, true, [running])` over a 1M-element `maps:from_list/1` yields 245 `{maps,from_list,1}` `out`/`in` pairs on OTP 29.0.5 (247 for `from_keys/2`, 16 for `keys/1`) and exactly ONE on DREAM, carrying the CALLER's MFA rather than the BIF's, which is the signature of a single uninterrupted native body. Fixing these four is necessary but NOT sufficient for `maps_SUITE`'s four `*_trapping` cases: those count only the pairs whose MFA is the trapping BIF, so they also need the row below. |
| A yielding BIF reports the CALLER's MFA in the `running` trace | `dreamvm-interp` dispatch / `dreamvm-sched` run loop | While a native BIF is suspended mid-work, OTP's current function for the process is the BIF's own export entry, so the `running` trace brackets the suspension with `{trace, P, out, {M,F,A}}` / `{trace, P, in, {M,F,A}}` naming the BIF. DREAM's slot-boundary MFA comes from `DreamModule::function_at_ip` over the interpreter's resume `ip`, which is the CALL SITE, so it names whatever function invoked the BIF. Measured on `lists:member/2` over a 3M-element list: OTP reports 46 pairs under `{lists,member,2}` and DREAM reports 46 pairs under the calling fun. The count is identical, so the yielding itself is right and only the reported name is wrong. `lists:reverse/2` behaves the same way. | Controlled by `erlang:length/1`, where OTP ITSELF reports the caller (`length/1` is the inline `i_length` instruction, not a BIF frame) and DREAM matches it exactly: DREAM's MFA reporting is correct for the inline case and wrong only where a BIF frame is suspended. This is the second prerequisite for `maps_SUITE`'s four `*_trapping` cases and independent of the maps row above: their helper counts only pairs whose MFA equals the trapping BIF, so a maps BIF that learned to yield today would still be counted zero. The interpreter already carries the park state the fix needs next to the continuation (`yielding_bif`, `yielding_bif_dst`, `yielding_bif_fail` on the process); what is missing is the BIF's own MFA alongside them, set at the 13 `bif_yielding_step` / `bif_opcode_yielding_step` call sites and preferred over `function_at_ip` at both scheduler trace edges. Close it with a `running`-flag differential over `lists:member/2`, which needs no maps work at all. |
| Sequential-trace tokens on distributed spawn | `dreamvm-distribution` | `DOP_SPAWN_REQUEST_TT` (op 30) and `DOP_SPAWN_REPLY_TT` (op 32) carry no token, so a trace crossing a distributed spawn loses its link. | One wire signal is *two* seq-trace events: the sender advances its serial twice, and the receiver steps back one for the request event before restoring. Installing the token without that arithmetic leaves a silent hole rather than an obvious break, so this needs a live-peer differential. The exact OTP 29.0.5 arithmetic for the accepted and refused paths is recorded in `backlog.md` so it is not re-derived. A design question is open: DREAM decodes the argument list in the router instead of delivering it to the child as a message, so OTP's second seq-trace message has no direct counterpart. |
| `erl_debugger` deep frame / x-register inspection | `dreamvm-interp` | `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, and `peek_xreg/3` are unavailable. Attach, breakpoints, auto-hit, suspend, resume, `breakpoints/1,3` enumeration, and `breakpoint/3`'s line-level taxonomy are complete. | Two substrates, both waiting on the register-storage and call-convention decisions in the runtime architecture program: a register snapshot taken at the suspend point, and a frame view over DREAM's separate call and Y stacks. Answering from an approximation would be a false-parity mock, so these raise `undef` until the substrate exists. Executable-line data is available (`DreamModule::line_map` plus `breakpoint_lines`), which is what backs enumeration and the line-level verdicts. Separately, `breakpoint/3`'s `{unsupported, Module}` needs OTP's load-time instrumentation-flag snapshot, which DREAM does not model; see `backlog.md`. |
| Remaining modern-socket option levels and multihoming entry points | `dreamvm-bif-inet` | The modern host's option table is still smaller than OTP's. `{socket, bindtodevice | debug | dontroute | oobinline | passcred | priority | rcvlowat | sndlowat | timestamp | timestampns}`, the `{ip, ...}` options beyond `tos`, `ttl`, and the receive-ancillary enables, `{tcp, congestion | cork | keepcnt | keepidle | keepintvl | maxseg | user_timeout}`, `{udp, cork}`, and the modern `{sctp, ...}` level all answer `{error, {invalid, {socket_option, _}}}` and report `false` from `is_supported(options, _)`, where OTP accepts them. `setopt_native/3`, `getopt_native/3`, `bind/3`, `peeloff/2`, `socknames/2`, and `peernames/2` are not intercepted, so they raise `error:notsup` from `prim_socket.erl`'s stub where OTP answers `ok`, `{ok, Value}`, `{error, enoprotoopt}`, `error:badarg`, and `{error, enotsup}` respectively. | Every named family from the previous row is closed and differential-locked in `dream_socket_modern_ops_diff`: `ioctl/2,3,4` with its request and flag capability tables, `open/1,2` fd adoption with `{socket, domain}`, `{socket, acceptconn}` and `{otp, fd}`, `sendv/3`, `sendmmsg/4`, stream `sendmsg`/`recvmsg`, the IPv4 receive-ancillary controls with live cmsg decode and encode, and the nine IPv6 protocol toggles. Two of the row's entries did not survive contact: `{socket, type}` already worked, and "timeouts" was not a gap at all, because OTP refuses `{socket, rcvtimeo}` and `{socket, sndtimeo}` itself (esock owns its own timing). Closing the rest is the same table-driven work, measured against live OTP the same way. |
| `nodes(known)` omits `'nonode@nohost'` | `dreamvm-sched` / node registry | OTP includes `'nonode@nohost'` in the `known` set on a live node; DREAM does not. | The registry-population sibling of the monitor and send locality classification, not the same defect: that one was about how a node name is classified at a call site, this one is about which names the known-node registry carries. Close with a `nodes/1` differential across the `visible`, `hidden`, `connected`, and `known` sets. |
| `gen_sctp` address-bearing options and `connectx_init` | `dreamvm-bif-inet` | The classic module is hosted natively: open, listen, blocking `connect` on the `comm_up` notification, `connect_init`, send, receive, `eof`, `abort`, `peeloff`, notification decoding, the active `{sctp, ...}` message, and the scalar and fixed-layout `sctp_*` options all match OTP 29.0.5 on this host. `sctp_primary_addr`, `sctp_set_peer_primary_addr`, `sctp_peer_addr_params`, `sctp_status`, and `sctp_get_peer_addr_info` answer `{error, einval}`, and `connectx_init/3,4,5` answers `{error, enotsup}`. | The five options embed a `sockaddr_storage` under a `packed, aligned(4)` attribute whose offsets DREAM does not reproduce; a mis-encoded value would be accepted by the kernel while meaning something else, so they refuse loudly. `connectx_init` needs `sctp_connectx(3)`, a libsctp helper with no `socket(2)` equivalent. Close them with live-association differentials. |
| A cookie changed after boot does not reach the *inbound* handshake | `dreamvm-node` distribution | After `erlang:set_cookie/{1,2}`, DREAM authenticates outgoing handshakes with the new cookie but still validates *incoming* ones against the cookie its listener bound with, so a peer holding the new cookie is rejected where OTP accepts it. OTP resolves both directions through `auth:get_cookie(Node)` per handshake (`dist_util:handshake_other_started`). | Narrow residual of the closed `erlang:set_cookie` row; the outgoing direction and the whole `get_cookie`/`set_cookie` value surface are differential-locked (`dream_set_cookie_dist_diff`). The acceptor's cookie is fixed when erly's `bind` creates the listener and there is no per-accept hook, so closing this needs an erly listener API before the DREAM-side wiring. Reproducer in `backlog.md`. |
| BIF `error_info` maps disagree with OTP on 70 functions, 53 of them `erlang` BIFs | `dreamvm-bif-erlang` / `dreamvm-interp` | OTP attaches an `error_info` map to a BIF's `badarg` describing which argument was wrong and why; `erl_error` renders it into the message a user actually reads. The class and reason are right throughout; the explanation is absent, or blames the wrong argument. | The count is measured, not hand-tallied. Eighteen upstream suites define an `error_info/1` case; eleven drive it through `error_info_lib` and the rest carry a private copy. Swapping that helper for one that PRINTS each `{Module, Function, Args}` triple's rendered exception turns all of them into a probe that runs unchanged on both engines: 828 calls across the thirteen suites that need no live peer, of which 210 diverged across 86 functions. Two shapes explained everything closable at this layer: a missing `#{module => FormatModule}` marker on the functions OTP implements in ERLANG (`badarg_with_info/1` / `error_with_info/2` call sites), and a missing `cause => badopt`, which selects a whole formatter branch rather than adding a line. 66 calls across 16 functions are closed and locked by `dream_error_info_enumeration_diff`. What is left is NOT one shape: 53 `erlang` BIFs (110 calls, `exception_SUITE`) each need their own argument-by-argument comparison, five `code` coverage-mode BIFs raise without the frame OTP synthesises or are unimplemented, `atomics`/`counters` still miss the `new/2` option cause, the `system_limit` class for an oversized array, and the `badarith` OTP's `sub/3` gets from negating a non-integer, and six `re` entry points differ only in the regex engine's own compile diagnostic (a DEFERRED `c-pcre2` matter, not an `error_info` one). |
| `io_SUITE:error_info` hangs DREAM | `dreamvm-bif-erlang` `dreamvm_user_io` | Replaying the 127 `io:*` calls `io_SUITE:error_info/1` covers stops DREAM permanently: `dreamvm_user_io:encode_for_device/2` calls `unicode:characters_to_binary(a, unicode, utf8)` on a non-chardata argument, the `user_sup` child dies, and every later `io:*` call waits on a dead io server. OTP completes all 127. | Found by the `error_info` enumeration, and it BLOCKS the largest single share of that register row: 127 of the 955 enumerable calls cannot be compared at all until it is fixed. Two divergences are already visible before the hang: a dead device answers `*** unknown error: terminated` where OTP says `*** argument 1: the device has terminated`, and `io:put_chars(io_SUITE, "test")` (an unregistered atom device) WRITES to the default device and returns `ok` where OTP raises `badarg` with `*** argument 1: the device does not exist`. |
| `lists:merge/umerge` copy where OTP returns the argument itself | `dreamvm-bif-erlang` / `dreamvm-interp` | OTP's merge fast paths return an argument list unchanged when the merge is degenerate, so `erts_debug:same(S, lists:umerge([], S))` is `true`; DREAM builds a fresh list and answers `false`. Observable through `erts_debug:same/2` and as extra heap pressure and GC work on a hot merge. | `erts_debug:same/2` is itself correct here — `dreamvm-bif-erlang/src/erts_debug.rs` compares tagged words the way `erts_debug_same_2` does — so this is a real sharing gap, not a probe artifact. Isolated to the merge path specifically by probing a *runtime-built* list, which rules out the literal-pool row below as the cause. `lists_SUITE.erl:825` is the upstream assertion. |
| Module literals are not pooled | `dreamvm-interp` loader | Two occurrences of the same literal (`[a,b,c]`) in a module are physically distinct terms on DREAM and one shared term on OTP, where the loader interns a module's literals into a per-module pool. Observable via `erts_debug:same/2`, and as duplicated heap for every literal a module mentions more than once. | The second, independent cause behind the same `lists_SUITE` failures as the row above; they were separated by probing a runtime-built list, which fails only for the merge path. Control probe: `reverse(reverse(L))` is `false` on both engines, so the test discriminates sharing rather than merely structural equality. Closing this is loader-side and touches term representation, so it is held against the runtime architecture program rather than done independently. The upstream oracles for both sharing rows are the six files in the pinned tree that call `erts_debug:same/2` — `lists_SUITE`, `maps_SUITE`, `binary_module_SUITE`, `map_SUITE`, `native_record_SUITE`, and the `binary_prop` property helper. `bs_construct_SUITE` is not one of them despite looking like it should be: its sharing check is commented out with "should use `erts_debug:same/2`, but this was disabled in PR-9372", so a divergence there has some other cause. Also the last difference in `erts_debug:size_shared/1`: OTP skips anything in a literal pool (`erts_is_literal` in `copy.c::size_shared`), so a compile-time constant like `{a, b}` answers 0 there and 3 on DREAM. Every runtime-built term now matches exactly, so this row is the whole remaining gap. |
| `binary:replace/3,4` refuses a fun replacement | `dreamvm-bif-erlang` | OTP accepts a `fun((binary()) -> iodata())` as the replacement and calls it per match; DREAM raises `badarg`. `binary:replace(<<1,2,3,4,5>>, [<<4,5>>], fun(M) -> <<"[", M/binary, "]">> end)` answers `<<1,2,3,91,4,5,93>>` on OTP. | Found by `binary_module_SUITE:interesting`. OTP has it easier: its `replace/4` is pure Erlang over the `binary:matches` NIF, so the fun call happens in BEAM code. DREAM implements `replace` natively, and calling a fun needs a `BifProcess`, which the `#[bif]` macro's plain form does not supply. The synchronous `BifProcess::apply_fun` would suffice — at most one call per match — but reaching it means either the `NativeOutcome::ApplyFunCall` protocol, whose resume arm lives in `dreamvm-interp`'s dispatch loop, or a macro form that hands a `BifProcess` to the body. |
| `return_to` fires for a minority of returns | `dreamvm-interp` / `dreamvm-trace` | With `{'_','_','_'}` under `[local]` and the `return_to` process flag, DREAM emits 12 of the 29 `return_to` events OTP emits over `Enum.each(1..5, fn _ -> MapSet.new(1..3) end)`, and none at all for `MapSet.new/1` where OTP emits 10. `call` matches for the same run. | Directly visible through `fprof`, the only OTP profiler that rebuilds its graph by replaying `call` / `return_to` rather than reading per-function counters: an unbalanced replay re-enters a function it never left, so `MapSet.new/1` reports CNT 10 against OTP's 5. The shape difference is where the event is armed. DREAM hangs a `ReturnTraceMark` at the CALL site, so a return out of a native BIF — and a return to a caller whose own entry carried no mark — emits nothing; `erl_trace.c` emits on return whenever the RETURNED-TO frame is under a `local` breakpoint and the process carries the flag. Four cases of `profile.fprof_test` pin it. |
| A `.beam` missing its `Recs` chunk loads instead of being refused | `dreamvm-interp` loader | A module compiled with a native record (`-record #empty{}.`) and then rebuilt with its `"Recs"` chunk deleted is `{error,badfile}` on C BEAM 29.0.5 and `{module,bad_beam_file}` on DREAM. DREAM defers the problem to call time: invoking the loaded function raises, where OTP never let the module in. The VM stays up either way. | Isolated to this one chunk, not to chunk validation generally: the same probe shows DREAM refusing an illegal `{move,nil,nil}` destination in the code chunk and a corrupt `"Attr"` chunk with `{error,badfile}`, matching OTP on both, and both engines accept a missing `"DbgB"` chunk when the emulator is not started with `+D`. So the loader's validation is sound apart from the record chunk it does not require. Loud-at-load rather than late-at-call is the contract the trust model rests on — runtime crates trust bytecode *because* the loader validated it — so this is a validation hole rather than a cosmetic timing difference. Upstream oracle: `erts/emulator/test/code_SUITE.erl:bad_beam_file/1`, whose fourth assertion this is. |
| The ETF conversion BIFs emit no `call` trace event | `dreamvm-interp` dispatch / `dreamvm-trace` | `erlang:trace_pattern({erlang,term_to_binary,2}, true, [])` answers `1` on both engines and `erlang:trace(Pid, true, [call, arity])` answers `1` on both, but DREAM never delivers the `{trace, Pid, call, {erlang,term_to_binary,2}}` the call then produces on OTP. `erlang:binary_to_term/1` and `/2` behave the same way. The traced process runs to completion and the tracer's first message is the `'DOWN'`. | Narrow and specific rather than a BIF-wide gap, which is what makes it closable: measured one shape per VM against OTP 29.0.5, `erlang:phash2/2`, `erlang:md5/1`, `binary:copy/2`, `maps:from_list/1`, `lists:reverse/2`, `lists:member/2`, `binary:match/2`, `erlang:term_to_binary/1` and `erlang:term_to_iovec/1` all trace correctly on DREAM, and `erlang:list_to_binary/1` and `erlang:setelement/3` trace on NEITHER engine (both compile them away), so the probe discriminates rather than merely finding silence. Only `term_to_binary/2` and `binary_to_term/1,2` are missed. Silent rather than loud: `trace_pattern` reports a match, so a caller has no signal that the event will never arrive. `erts/emulator/test/binary_SUITE.erl`'s `t2b_deterministic` is the upstream oracle — its `rinse_and_repeat/2` blocks on that exact event, and reaching it needs no map larger than a few hundred thousand keys. |
| `call_memory` counts calls but not words allocated natively | `dreamvm-interp` | `trace_info(MFA, call_memory)`'s hit count is exact; its allocated-word column counts only what the interpreter's data-construction opcodes built. A function allocating inside a BIF reports 0. `T:build/2` (cons + tuple per step in bytecode) answers `{call_memory, [{Pid, 6, 25}]}` on both engines; `T:viabif/1` (all allocation inside `erlang:integer_to_binary/1`) answers 3 words on OTP and 0 here. | `tprof`'s `combine_trace` drops zero-measurement rows, so a workload allocating mostly in BIFs returns an EMPTY table rather than a short one — the failure looks like "no matching functions" rather than like a wrong number. `ProcessImpl::alloc_words` is DREAM's stand-in for OTP's `get_allocated_words` reading `htop`; DREAM has no single heap pointer, so charging has to move to the term-allocation seam and cover Rust-side builds. The `any_call_memory_active()` gate that keeps this free when unprofiled already exists. Two cases of `profile.tprof_test` pin it. |
| No `trace_file_drv` or `trace_ip_drv` linked-in driver | `dreamvm-port` | `dbg:trace_port(file, Name)` loads `trace_file_drv` through `erl_ddll:load_driver/2` and then `open_port({spawn, "trace_file_drv n " ++ Name}, [eof])`. DREAM ships neither driver, so the load fails, the `spawn` port falls through to an OS command that does not exist, and the trace file is never written. | Surfaces as `{error, empty_trace}` out of `fprof:profile/1`, which Mix's `profile.fprof` turns into a `TryClauseError`. `fprof:apply/3` forces this path, so the standard Mix flow depends on it. The driver protocol is small and its port command string is the documented interface: a header plus length-prefixed term binaries, optionally wrapped across N files. One case of `profile.fprof_test` pins it. |
| One `sofs` documentation example diverges | `dreamvm-interp` | A `-doc` example in `sofs` does not reproduce OTP's result under `ct_doctest`. | Only became visible once `re:run` honoured `dupnames`: before that every doc block was skipped as unrunnable, so this was hidden rather than absent. Not yet isolated to a call. The same unblocking makes every other suite's doc examples real coverage. |
| A terminating process emits a trailing `out` under the `running` trace flag | `dreamvm-sched` run loop | A process traced with `erlang:trace(P, true, [running])` gets `{trace, P, in, MFA}` as its LAST event on OTP: the termination path emits `am_out_exiting` / `am_out_exited` only under `F_TRACE_SCHED_EXIT`, the separate `exiting` flag (`erl_process.c:10562`, `:14778`), and never a plain `am_out`. DREAM emits `out` at the final schedule-out regardless, so a `running` trace ends with an unpaired `out`. | Found while reducing `maps_SUITE`'s `*_trapping` cases: OTP's own `count_nr_of_yields/2` helper pairs each `out` with the immediately following `in` and exits `other_sched_mismatch` when one is unpaired, so this alone fails those cases even before the non-yielding maps BIFs above do. Independent of maps and of yielding; close it with a `running`-flag differential comparing the full event sequence for a process that runs and exits, which is what surfaced it. |
| Healed-partition hand-back in the distributed application controller | `dreamvm-sched` `dreamvm_dist_ac.erl` | DREAM's `{nodeup,_}` clause reconciles a healed partition by handing the application back; real OTP `dist_ac` has no `nodeup` clause and deliberately does not. | An additive-looking behaviour that pure-BEAM code can observe, so it needs either removal or an explicit intentional-deviation entry. Not yet provable either way here: `ClusterLab` cannot sever a link without the seed dialer redialing, so a true partition/heal differential is unbuildable against the current harness. The harness gap is the first thing to close. |
| `code:root_dir/0` moves, and the OTP tree it names is not on disk | `dreamvm-interp` `resolve_dream_root` / `dreamvm-code-server` embedded archive | OTP fixes the root once at boot from the `-root` init flag (`code_server.erl`: `do_dir(Root, root_dir, _) -> Root`) and never moves it. DREAM re-derives it from the *live* code path on every call, so loading one application out of the in-binary OTP archive rewrites the answer for the whole VM: `:code.root_dir()` reports the Elixir install root before `Mix.ensure_application!(:sasl)` and the virtual `/__dream_embedded_otp__` after it. Neither root has an `erts-<vsn>` tree on disk, and `/__dream_embedded_otp__` has no on-disk existence at all. | `mix release` with `include_erts` is the visible consumer: it copies files *out of* the tree `code:root_dir/0` names, so seven cases in `elixir/lib/mix/test/mix/release_test.exs` fail, two on the moving value alone and five on the missing tree. Two separable pieces: pin the value for the VM's lifetime (VM-scoped rather than a process-global `OnceLock`, because several VM runtimes share one OS process), and decide what an embedded-OTP DREAM should answer, since a root a user cannot `File.cp_r` from cannot serve `include_erts`. DREAM already reads the `-root` flag it is passed (`init:get_argument(root)` answers), so the first piece has an authority to use rather than a heuristic to keep. |
| Interpreted Erlang runs 15-65x slower than C BEAM, worst on `io_lib:format` | `dreamvm-interp` `run_slot` / `dispatch_resolved_mfa`, `dreamvm-term` register and heap churn | Not a logger defect, and not a plain-external-call defect either. Measured as instructions:u per operation on both VMs from the same fixture, release, P-core pinned, boot removed by a two-point slope: `io_lib:format("~s", ["hello world"])` 65x, `persistent_term:get/1` 33x, `ets:lookup/2` 19x, `lists:reverse/1` over 100 elements 16x. A fully-qualified `M:f/1` loop into ordinary Erlang is NOT in that set: the JIT compiles it and it costs 172 instructions an iteration, faster in wall terms than OTP. The gap concentrates in two places. Calls that reach a BIF or an interpreter intercept pay the MFA funnel (`dispatch_resolved_mfa` is 9-13% of the `ets:lookup` and `persistent_term:get` profiles). Everything else is term and heap churn: `Region::bump` plus `drop_word` are 17.5% of the `io_lib:format` profile, and `drop_word` is reached mostly from `store_register`, so every register write drops the old term and clones the new one where C BEAM copies a word. | This subsumes the earlier "synchronous `logger_std_h` write is ~65x slower" row, which attributed the cost to the logger write path; it is not there. Three costs have been removed so far, each measured as instructions:u with three runs a side and under 0.03% spread: two `String` allocations per external call in the BIF-table probe (-16.4% on external-call-bound code), an O(n) function-list scan per JIT-hooked local call (-5.6% on `io_lib:format`), and the ordered intercept chain now skipped for modules no arm can claim (-9.5% on `ets:lookup`, -2.9% on `persistent_term:get`, -1.6% on `io_lib:format`). Cumulative on this lane: `io_lib:format` -7.1%, `ets:lookup` -9.5%. The remaining first-order item is the per-register-write term drop and clone, which is a term-representation decision rather than a dispatch one and needs its own design. Raising the per-slot reduction budget five-fold moves none of these rows, so per-slot scheduler overhead is not part of this gap in a single-process VM. |
| Reductions are charged per instruction, not per call | `dreamvm-interp` `StandardCost::cost` | DREAM charges one reduction for every IR instruction except a listed set of free ones, and calls this the "uniform BEAM model". OTP charges nothing for ordinary instructions. The pinned OTP 29.0.5 runs the `jit` flavor (`erlang:system_info(emu_flavor)` answers `jit`, and `erlexec` offers no `emu` build at all), so the authority is the JIT's accounting, not the interpreted emulator's: `a.dec(FCALLS)` appears at function *ingress* (`i_test_yield`, whose `ops.tab` comment reads "Handles yielding on function ingress (rather than on each call)"), at `return` (`emit_return_do`), at a BIF call (`emit_call_light_bif_shared`), and at a NIF call (`emit_call_nif_yield_helper`); a tail call (`emit_i_call_only`) is a bare `jmp` that charges nothing and lets the callee's ingress pay. The emulator reaches the same totals from the other end, with `FCALLS--` five times in the whole instruction set: four `DISPATCH` arms (`emu/macros.tab`) and `loop_rec_end` (`emu/msg_instrs.tab`). Measured as marginal reductions per loop iteration, `(reds(2N) - reds(N)) / N` at N=1000, each loop in a freshly spawned process under `+S1`, same `.beam` on both engines. OTP is flat at 1.0 for every body that adds no call, however many instructions it adds; DREAM's number tracks the instruction count. Empty body 1.0 vs 5.0; ten arithmetic ops 1.0 vs 17.0; four guard tests 1.0 vs 5.0; five guard BIFs (`tuple_size`, `byte_size`, `length`, `abs`, `hd`) 1.0 vs 5.0; tuple build plus three `element/2` plus cons plus match 1.0 vs 8.0; ten-element list build 1.0 vs 6.0; map build, update and `map_get` 1.05 vs 10.0; `<<A:32,B:32,"abc">>` 1.02 vs 9.06; `try`/`catch` with no exception raised 1.0 vs 8.0; a fully-qualified self tail call 1.0 vs 5.0. Where a call IS added the ratio holds but the OTP side moves as the model predicts: non-tail local call plus return 3.0 vs 19.0, non-tail external call plus return 3.0 vs 19.0, fun call plus return 3.0 vs 16.0, `apply/3` plus return 3.0 vs 19.0, a BIF call (`erlang:phash2/2`) 2.0 vs 13.0. | Observable through `process_info(P, reductions)`, `statistics(reductions)`, `erlang:bump_reductions/1`, and anything that reasons about a process's share of a scheduler slot, so a suite asserting reduction counts sees the wrong number and every process yields about five times more often than on OTP. It is NOT a throughput cause on its own: a five-fold `SLOT_BUDGET` raise, which removes four fifths of the slot switches, moved `io_lib:format`, `ets:lookup`, and `lists:reverse` by less than 0.2% instructions:u in a single-process VM. The non-call work OTP does charge, it charges as an explicit BIF-level bump rather than per instruction: `erlang:send` adds 4 (`ERTS_VBUMP_REDS(p, 4)`, `bif.c`) plus one per `ERTS_MSG_COPY_WORDS_PER_REDUCTION` words copied (`erl_message.c`), and GC returns its own cost from `erts_garbage_collect_nobump`; DREAM already mirrors the send charge as `SEND_COST = 4` and the GC charge separately, so those stay where they are. The cost model change itself is small (invert the match so the call-shaped instructions charge 1 and everything else charges 0), but its blast radius is every test that asserts a reduction count, plus the JIT's own accounting, so it needs a dedicated slice. |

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
and OUT-OF-DOMAIN row below untouched. ADR 0045 makes no static-packaging or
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
| TLS 1.2 renegotiation; session-ticket export/replay (`{use_ticket,_}`); `{reuse_session, Ref}`; 0-RTT | `dreamvm-bif-ssl` | rustls 0.23 deliberately omits 1.2 reneg and keeps the ticket/PSK (`Tls13ClientSessionValue`) `pub(crate)`, so the resumption secret is structurally unreachable without forking rustls. Auto resume + `{reuse_sessions,_}` do work. Track an upstream/backend path rather than forking private rustls state. |
| SLH-DSA | `dreamvm-bif-crypto` | A crate exists, but no mature, audited stable safe-Rust backend currently meets DREAM's security-primitive bar. Re-evaluate on backend maturity, not merely publication. |
| Argon2 direct-MFA raw versions other than 16/19 | `dreamvm-bif-password` | The reference C NIF accepts any `u32` version; RustCrypto Argon2 models versions 16 and 19. DREAM is exact for those and the package wrapper normalizes to 19. |
| Post-fullsweep heap sizing headroom | `dreamvm-gc` | DREAM grows the post-fullsweep heap to fit twice the survivor count where OTP passes the survivor count undoubled, reserving roughly double OTP's headroom. Deliberate but currently unmeasured: a tight one-table-step grow made a monotonically-growing live structure thrash major collections. An allocation strategy rather than observable-contract surface, matching the `min_heap_size` row below; [BEAM compatibility](../stewardship/beam-compatibility.md) grants DREAM its own allocation strategies. Whether the constant is *right* is a process-density question owned by the runtime architecture program's density gate, not a parity question, and it must be re-derived under the selected compacting word heap regardless. |
| Custom `-epmd_module Mod` | `dreamvm-node` | Niche custom-registrar feature; fails loud (`CustomEpmdModuleUnsupported`), not a silent wrong result. |
| `min_heap_size` post-GC floor not enforced | `dreamvm-process` | Observable only via GC-timing/`process_info` heap-size edges; behavioural impact tiny. |
| Exact numeric value of large-map `erts_internal:map_next/3` paths | `dreamvm-bif-maps` | OTP encodes private ERTS HAMT trie positions in four-bit path elements; DREAM's persistent map uses `imbl` with different private geometry and encodes an index into its immutable iteration snapshot. Both expose non-negative integer paths with the same tuple/list continuation shapes, bounded chunks, invalid-type and negative-path errors, and complete immutable traversal. OTP's public `maps` API treats the path as opaque and only round-trips it. Direct callers can observe different numbers and representation-dependent results for hand-authored non-negative paths, so this is documented rather than claimed as exact path-value parity. |
| Backward (N-1) OTP stdlib selection | `backlog.md` | Post-1.0, and about running against older OTP, not a current-pinned-parity gap. |
| `prim_inet:open/3,4` returns `{error, eafnosupport}` | `dreamvm-bif-inet` | Port-vs-resource impedance: OTP hands back an `is_port`-guarded linked driver port; a resource-returning shim would not be a usable handle. High-level `gen_tcp`/`gen_udp`/`inet` paths are shadowed natively, so direct callers are rare. Genuine design reason, not consumer-gating. |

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
does not match OTP because OTP's behaviour is a bug, not intended semantics. Each
deviation is documented in code, differential-locked to pin it, and reported
upstream. Recorded here rather than decided silently: they touch the BEAM-compat
non-negotiable. None of them changes a result OTP actually returns.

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

- `ssl:update_keys/2` on a TLS1.2 socket. OTP 29.0.5 crashes the caller (no
  version guard; gen_statem exit) despite `update_keys/2` being documented
  "TLS-1.3 Only". DREAM returns a clean `{error, not_supported}` and keeps the
  connection usable, favouring resilience over bug-for-bug replication of an
  upstream crash. Differential
  `ssl_update_keys_diff::update_keys_tls12_dream_declines_gracefully_where_otp_crashes`
  pins it; recorded in `upstream-issues.md`. Reversible pre-1.0 if the
  maintainer prefers strict bug-for-bug.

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
