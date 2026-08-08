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

> **One intentional deviation.** `ssl:update_keys/2` on a TLS 1.2 socket: OTP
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
[ADR 0041](../decisions/0041-cli-c-backend-forwarding.md) forwards them to the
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
| Garbage-collection trace events are always tagged `gc_minor_*` | `dreamvm-sched` | DREAM runs full sweeps (`ProcessHeap::gc_major_roots` on an explicit `garbage_collect/0,1`, and `gc_minor_roots` escalates internally) but labels every event `gc_minor_start` / `gc_minor_end`. OTP tags the same collections `gc_major_start` / `gc_major_end` (`erl_gc.c:827`, `:870`). | The `Info` proplist itself is correct; only the tag is. The start tag must be chosen *before* the sweep, and DREAM's minor pass can escalate to a major one after that point, so this needs the sweep kind decided up front rather than a rename at the emit site. |
| `erl_debugger` deep frame / x-register inspection | `dreamvm-interp` | `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, and `peek_xreg/3` are unavailable. Attach, breakpoints, auto-hit, suspend, resume, `breakpoints/1,3` enumeration, and `breakpoint/3`'s line-level taxonomy are complete. | Previously classified DEFERRED. The executable-line table is landed: `debug_line` / `executable_line` markers are retained at lowering into `DreamModule::line_map` + `breakpoint_lines`. What remains is the suspend-point register snapshot and the interleaved stack view, both waiting on the register-storage and call-convention decisions in the runtime architecture program. Separately, `breakpoint/3`'s `{unsupported, Module}` needs OTP's load-time instrumentation-flag snapshot, which DREAM does not model (see `backlog.md`). |
| Remaining modern-socket operations | `dreamvm-bif-inet` | Stream `recvmsg`/`sendmsg`, `sendmmsg`, `sendv`, ioctl, opening an existing descriptor, the `{socket, domain}` / `{socket, type}` option pair beyond `type`, IPv4 receive-ancillary controls, timeouts, and several IPv6 protocol toggles are absent on the modern `socket` host. | The classic option surface is closed: every `setopts` name now round-trips through `getopts` on all three descriptor kinds, per-kind name omission matches the driver, and `netns` enters the namespace at `socket(2)` (or reports the host's own `eperm` / `enoent`) instead of being accepted and ignored. What remains is modern-host *operations* rather than options. `high_watermark`/`low_watermark` are stored and reported exactly; they still lack the driver's busy-port backpressure, which needs a send-queue model rather than an option fix. |
| `gen_sctp` address-bearing options and `connectx_init` | `dreamvm-bif-inet` | The classic module is hosted natively: open, listen, blocking `connect` on the `comm_up` notification, `connect_init`, send, receive, `eof`, `abort`, `peeloff`, notification decoding, the active `{sctp, ...}` message, and the scalar and fixed-layout `sctp_*` options all match OTP 29.0.5 on this host. `sctp_primary_addr`, `sctp_set_peer_primary_addr`, `sctp_peer_addr_params`, `sctp_status`, and `sctp_get_peer_addr_info` answer `{error, einval}`, and `connectx_init/3,4,5` answers `{error, enotsup}`. | The five options embed a `sockaddr_storage` under a `packed, aligned(4)` attribute whose offsets DREAM does not reproduce; a mis-encoded value would be accepted by the kernel while meaning something else, so they refuse loudly. `connectx_init` needs `sctp_connectx(3)`, a libsctp helper with no `socket(2)` equivalent. Close them with live-association differentials. |
| Generated-release tool residuals | `dreamvm-cli` | Unmodified generated scripts for exact-version `include_erts: false` Mix releases now run through DREAM, including detached `daemon`/`daemon_iex`; installed `run_erl`/`to_erl` cover that directory-based protocol. `run_erl`'s whole command grammar is covered: foreground and `-daemon`, directory and explicit pipe names. Releases that bundle C ERTS are covered by `dreamvm link --release-root`, which overlays the bundled `erts-<vsn>/bin` in place and reverts. The `heart` watchdog is real on Unix: `-heart` reaches `init_args`, DREAM ships the watchdog program, and a stopped heartbeat runs `HEART_COMMAND`. The standalone `erl_call` interface is covered: DREAM installs the entry, joins the cluster as a hidden node over a real dist handshake, and reproduces the whole documented flag set along with `ei_print_term`'s result rendering, the `ei_format` argument dialect, and the exit statuses scripts branch on. Its two unsupported switches, `-R` and OTP's private `-__uh_test__`, are refused rather than accepted and ignored. | `dreamvm daemon --release-root` remains the route that leaves a bundled release untouched. Keep the residuals separate: script selection/overlay, PTY helper grammar, watchdog lifecycle, and remote-call CLI are distinct owners. |
| `gen_server:multi_call` to a node that is not alive | `dreamvm-sched` / process monitors | DREAM blocks forever where C BEAM returns the node in `BadNodes`. `mc_send/6` expects `erlang:monitor(process, {Name, Node})` on a non-alive node to either raise `badarg` or deliver a `noconnection` DOWN; DREAM appears to do neither, so `mc_recv/5` waits with no timeout. | A hang, not a wrong value, so it outranks an ordinary mismatch. Found when a `global:trans` issued before distribution came up captured `nonode@nohost` and wedged in `del_lock`. `dreamvm_dist_ac` now gates on a real node name so it cannot reach that state, but any caller passing a stale or down node still hits it. Close with a `multi_call` differential against C BEAM. |
| `peer:start_link/1` children die when the origin is a DREAM node | `dreamvm-node` distribution | A default-distribution peer child (`peer:start_link(#{name => _})`, which is what `?CT_PEER()` expands to) boots, connects back, and returns `{ok, Peer, Node}`, and then the child node disappears from `nodes()` and from EPMD within about 100 ms. OTP keeps it up for the origin's lifetime. | The defect is origin-side, not child-side: a C BEAM child under a DREAM origin dies the same way, while a DREAM child under a C BEAM origin survives. Not escript-specific (a `dreamvm erl -noinput` origin reproduces it). The child halts gracefully (`init exit code=0`), and an instrumented `peer.erl` on the child proves neither `origin_link`'s DOWN-halt nor `start/0`'s catch-all halt fires, so the shutdown originates below `peer.erl`. That makes `?CT_PEER()`, Common Test's documented peer-node convention, unusable. Reproducer and the full engine matrix are in `backlog.md`. |
| `erlang:set_cookie(node(), Cookie)` does not take effect | `dreamvm-node` distribution | The call returns `true`, but `erlang:get_cookie()` still reports the previous cookie and outgoing handshakes keep using it, so connecting to a node started with the new cookie fails authentication at `challenge_reply`. OTP applies it as the node's default cookie for all subsequent connections. | Three-line reproducer in `backlog.md`. Found while building the `ct_master` differential; every test harness that sets a cookie programmatically rather than via `-setcookie` hits it. |
| `ct_master:run/1` loses the master-to-test-node connection | `dreamvm-node` distribution | `ct_master` itself works on DREAM: test-spec parsing, node aliases, `{eval, _}` on nodes, the remote `spawn_link(Node, ct_master, init_node_ctrl, _)`, the remote Common Test run, and the generated log tree all behave as on OTP. Partway through the run the master's `monitor_node` fires `nodedown`, so the master records `nodedown` where OTP records the node's `{2,1,{0,0}}` tally, and the test node prints `Connection to master node ... is lost. Can't report result!`. | The test node's own run still completes correctly with the same tally and the same logs, so this is the transport, not Common Test. Same family as the `peer` row above (an established connection torn down), but a distinct symptom, because both nodes survive here. Close both before adding a maintained `ct_master` differential. |
| Healed-partition hand-back in the distributed application controller | `dreamvm-sched` `dreamvm_dist_ac.erl` | DREAM's `{nodeup,_}` clause reconciles a healed partition by handing the application back; real OTP `dist_ac` has no `nodeup` clause and deliberately does not. | An additive-looking behaviour that pure-BEAM code can observe, so it needs either removal or an explicit intentional-deviation entry. Not yet provable either way here: `ClusterLab` cannot sever a link without the seed dialer redialing, so a true partition/heal differential is unbuildable against the current harness. The harness gap is the first thing to close. |

### VERIFY: behavior still to prove

No open rows. Common Test breadth was the last one: the `event_handler`
`#event{}` stream is now differential-locked
(`dream_ct_event_handler_diff::dream_ct_event_handler_stream_matches_otp`), and
the distributed conventions produced observed mismatches, so they became the
`?CT_PEER()` and `ct_master` ADDRESS rows above rather than staying unproven.

### FEATURE-FLAG: explicit optional capabilities

The C backends are default-off in both their leaf crates and the stock CLI,
exactly as ADRs 0026 and 0027 specify. Explicit feature builds are maintained,
but they do not make the default executable parity-complete. wx is a separate
host-capability gate.

| Item | Where | Shape |
|---|---|---|
| `re` PCRE2-only constructs (`\X` graphemes, `(?R)`/subroutines, `(?(DEFINE))`, dupnames, CR/`\R` newline modes) | `dreamvm-bif-erlang` `re_pcre2.rs`; `c-pcre2`; ADR 0027 | The safe default is differential-locked for the subset it accepts. Explicit `c-pcre2` builds cover the PCRE2 tail; the optional harness has one environment-dependent compile-test defect, while its runtime assertions pass. Stock CLI builds do not enable it. |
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

BEAM-compat is the rule; this is the one consciously-chosen exception where DREAM
does not match OTP because OTP's behaviour is a bug, not intended semantics. The
deviation is documented in code, differential-locked to pin it, and reported
upstream. Recorded here rather than decided silently: it touches the BEAM-compat
non-negotiable.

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
