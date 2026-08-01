# OTP parity gaps and deferrals

This is the authoritative register of every way DREAM's behaviour differs from
pinned OTP 29.0.1: what diverges, why, and how each gap is tracked or resolved.
The per-module coverage snapshot lives in
[`beam-compat-matrix.md`](beam-compat-matrix.md).

DREAM targets full OTP parity. A deviation is treated as a bug unless it is
documented here as additive, intentional, or out-of-domain. Most entries below
are resolved and locked by a differential test against live OTP (each row names
the test); the few still-open gaps are noted inline.

OTP pin: **29.0.1**.

> **One intentional deviation.** `ssl:update_keys/2` on a TLS 1.2 socket: OTP
> 29.0.1 crashes the caller (no version guard; a gen_statem exit) even though
> the BIF is documented TLS-1.3-only. DREAM returns a clean
> `{error, not_supported}` and keeps the connection usable, favouring
> resilience over bug-for-bug replication of an upstream crash. The deviation
> is differential-locked
> (`ssl_update_keys_diff::update_keys_tls12_dream_declines_gracefully_where_otp_crashes`),
> recorded in `upstream-issues.md`, and reversible pre-1.0. See
> [Intentional deviations](#intentional-deviations) below.

## Taxonomy

Each deviation is classified as one of:

- **ADDRESS**: a real parity gap to close (some are resolved and locked by a
  differential test).
- **VERIFY**: expected to work but unproven; proved (or converted to ADDRESS)
  by a differential test against live OTP.
- **FEATURE-FLAG**: a heavy or host-dependent optional that ships
  present-but-off, enabled deliberately.
- **DEFERRED**: a genuine external constraint (an upstream library cannot
  express it, or matching OTP would compromise the safe-Rust posture).
- **OUT-OF-DOMAIN**: a durable ownership boundary (external client libraries,
  arbitrary C-NIF loading, hostile-tenant isolation, C-BEAM internals).
- **STALE-DOC**: already parity; a doc or comment said otherwise.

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

The shipped `dreamvm` binary defaults to the maximally-capable, full-parity
experience (`unsafe-jit`, the arena, jemalloc, and the embedded OTP/Elixir
bundle on per ADR 0024). A "safe" or lean build is the opt-out an advanced user
compiles with `--no-default-features`. The c-backend flags follow the same rule
(see FEATURE-FLAG).

## Detailed register

Every known deviation follows, grouped by classification. Resolved entries are
kept, not deleted: the resolution and its locking differential are part of the
record. Follow-on work flagged inside a row is tracked in `backlog.md`.

### ADDRESS: parity gaps to close

| Item | Where | Why it diverges | Notes |
|---|---|---|---|
| Core `LOCAL_EXT` and `term_to_binary(Term, [local])` (resolved) | `dreamvm-etf` / `dreamvm-bif-erlang` | VM-bound direct encoding, sizing, BIF/iovec output, Erlang decoding, and Rustler safe/trusted decoding now validate OTP's tag-121 block hash and compact same-VM identities without weakening portable ETF. | Same-VM, foreign/corrupt, nested, compressed-envelope, trailing-prefix, lifecycle-transition, terminal, and magic-reference cases are focused-tested. The generic `erly_etf::Term` bridge remains portable and rejects `LOCAL_EXT` by design. |
| Resource magic-reference recovery (direct ETF, textual, and generic distribution paths resolved; certification remains) | Rustler resource domain / ETF, distribution, and Erlang BIF integration | OTP saves a weak magic-reference association before ordinary `NEWER_REFERENCE_EXT` or `ref_to_list` exposure, then same-VM decode or `list_to_ref` looks it up; `LOCAL_EXT` is not involved. DREAM now does the same without letting bytes, generic trees, or text own or resurrect the allocation. | Direct and generic encode/decode plus textual round trips cover live same-VM recovery, re-encoded distribution return, expired ordinary fallback, foreign/context-free isolation, stale restart behavior, terminal-VM rejection, and sizing without save. The complete same-source differential matrix remains. |
| Unix-domain (`local`) **datagram** sockets (`gen_udp`/`socket` SOCK_DGRAM) (dedicated follow-on) | `dreamvm-bif-inet` | Stream `gen_tcp` `{local,Path}` works; `gen_udp` `{local,Path}` still returns `eafnosupport`. On inspection this is not bounded: `udp.rs` is inet-hardcoded down to the recv result type (`ReceivedDatagram = (SocketAddr,...)`, active-reader, connected/local_addr all `SocketAddr`). | Deferred to a dedicated lane with a full inet-UDP regression run (invasive change to a critical, extensively-differential-tested path: multicast/ancillary/active/connect/getstat). Concrete `UdpBacking`/`DatagramPeer` implementation plan recorded in backlog. Real use: syslog `/dev/log`, systemd sd_notify. |
| `socket:sendfile` blocking path (resolved) | `dreamvm-bif-file` + `dreamvm-bif-inet` | Cross-crate fix landed per the decided design: shared fd-handle in the lower `bif-inet` crate; `prim_file:internal_get_nif_resource/1` (file) constructs it, `prim_socket:sendfile/5` (inet) runs a safe `rustix` `sendfile(2)` on the reactor (async trap, no block_on). Differential-locked (`dream_socket_sendfile_diff`: whole/partial/large multi-chunk, peer bytes checksummed vs OTP 29.0.1). | Remaining follow-on (backlog): the nowait/`{select,_}` async path (`prim_socket:sendfile/4`) with partial-send continuation; and `socket:sendfile` over a modern `socket:open(local,...)` AF_UNIX socket (modern-socket AF_UNIX is itself unimplemented). Blocking path over TCP + classic sockets is the common case (Phoenix/Plug static-file). |
| Per-socket operation queues (concurrent readers race) (scoped substrate follow-on) | `dreamvm-bif-inet` | OTP's esock serializes same-class ops per socket (reader/writer/acceptor "current + queue" in `prim_socket_nif.c`): concurrent readers are strictly ordered, only the head is woken. DREAM arms readiness for all waiters, so they race on the nonblocking retry. | Observable only under concurrent same-socket readers/writers (uncommon; most designs have one owner per socket). Fix = per-socket per-class wait queue in `PrimSocketRegistry` (arm only the head; promote next on completion/cancel), a real substrate addition with its own lane. Backlog. |
| Receive failure collapsed to `closed` (resolved) | `dreamvm-bif-inet` | Modern `socket:recv` collapsed every read failure to `{error,closed}`; now splits `Eof(partial)` vs `Error(reason,partial)` with the real errno (via `io_reason`), building `{error,Reason}` / `{error,{Reason,Data}}` like OTP `recv_check_fail` + `socket.erl` `recv_error/2`. | Differential-locked `dream_socket_recv_reason_diff` + a unit test driving a real kernel RST to `econnreset`. Adjacent follow-on (backlog): `close` ignores `SO_LINGER {true,0}` (tokio split write-half sends graceful FIN on drop, never RST). |
| SCTP / `gen_sctp` (build-dependent capability plus proper-support follow-on) | `dreamvm-bif-inet` | OTP's esock NIF reports SCTP from its compile-time `HAVE_SCTP`, so pinning OTP 29.0.1 alone does not pin `socket:supports()` / `is_supported(sctp)`: builds without SCTP report `false/false`, while the current development-host build reports `true/true`. DREAM truthfully reports `false/false` until its native socket host implements SCTP, making an SCTP-enabled reference a known capability divergence rather than a product regression or a reason to advertise unsupported behavior. | `dream_socket_sctp_caps_diff` requires OTP's pair to be coherent, locks exact parity for an OTP build without SCTP, and locks DREAM to truthful `false/false` for an enabled OTP build. Real support still needs `socket:open(inet,seqpacket,sctp)` (OTP `{ok,_}` vs DREAM `{error,{invalid,{type,seqpacket}}}`) plus `gen_sctp:open/1` (OTP `eprotonosupport` vs DREAM `eafnosupport`). |
| Release-layout tools (mostly a model clarification) | `dreamvm-cli` | DREAM boots releases natively via `dreamvm daemon --release-root <rel>` (proven by `dream_mix_release_embedded_boot`), which replaces the generated `bin/<app>` wrapper, so `erts-<ver>/bin/erl`, `run_erl`, `to_erl`, `heart`, `erl_call` are not invoked on the native path. `OTP_VERSION` (resolved): was the one hard-error, now packed into the embedded OTP and differential-locked. The rest is one coherent secondary surface: running the generated `bin/<app>` shell wrapper directly (impersonating OTP's `bin/` + `erts-<ver>/bin/` tool layout). Split into 3 backlog follow-ons: (1) `bin/<app>` direct execution [medium: launcher/PATH plumbing: busybox multi-call + native `cluster rpc/ping` already exist], (2) `heart` real watchdog [substrate], (3) `run_erl`/`to_erl` PTY [substrate]. Not consumer-gated; scheduled work. |
| `async_dist` and `sensitive` process flags (resolved) | `dreamvm-process` | Both were stored and reported but applied to nothing (silent divergence); now applied. | `sensitive`: trace flags masked to 0 at every emission gate, `process_info` scrubs `messages`/`dictionary`/`{dictionary,Key}` (mq_len stays truthful), differential-locked `dream_sensitive_flag_diff` byte-identical to OTP. Crashdump: no-op (DREAM captures no payloads). `async_dist`: an async_dist sender is never parked at the dist-busy suspend seam (`suspend_on_dist_port`), matching OTP's `ignore_busy`, mechanism-proven (`async_dist_sender_is_not_suspended_by_busy_dist_port`; a full hermetic differential needs a saturated 2-node link, headless-fragile). Minor nuance (backlog): the `busy_dist_port` system_monitor arm is not async_dist-gated; niche, not suspension-relevant. |
| `apply_fun` synchronous re-entry bounded by native stack (resolved) | `dreamvm-interp` | The guard is unreachable by scheduler-run Erlang: local closures dispatch in-loop via `call_fun`; HO BIFs and external `fun M:F/A` trampoline through the resumable native path (stack unwinds between levels, memory-bound like C BEAM). Only direct `process.apply_fun` callers (SSL verify_fun, Env NIF seam) hit the synchronous path, and none produce an OTP-scale chain. Verified DREAM equals OTP at depth 20000; differential-locked (`dream_deep_fun_recursion_diff`). | The bare 256-level count is gone: `apply_fun_stack_exhausted` now leads with `stacker::remaining_stack()` against a 512 KiB red zone, the same probe `dreamvm-jit-cranelift`'s JIT re-entry guard uses, so the bound is bytes of machine stack on THIS thread rather than a level count calibrated for one profile and one stack size. `APPLY_FUN_MAX_DEPTH` survives only as the backstop where `remaining_stack()` returns `None` or misreports (the process main thread). The old count did not protect a debug build at all: at ~88 KiB per level an 8 MiB stack overflows around level 91, well before the cap could fire. |
| `erlang:monitor(port, P)` (resolved) | `dreamvm-bif-erlang`/`process`/`interp`/`port`/`sched` | Was a real out-of-box crash (`monitor_setup` badarg on `port`); now the full feature works end-to-end. | Landed in six steps: PortTable `monitored_by` + pending-DOWN queue drained on every death path, origin-half in `ProcessRareState`, monitor/demonitor intercepted in interp, `process_info(monitors)` emits `{port,P}`/`{port,{Name,node()}}`, scheduler delivers `{'DOWN',Ref,port,Object,normal}`. Differential-locked `dream_port_monitor_diff` (14 observables vs OTP 29.0.1). Ground-truth correction: `monitor(port,Atom)` is a registered-name lookup (miss returns ref + immediate noproc DOWN), not badarg; only pid/int targets badarg. No new BIF surface. Two edge follow-ons in backlog (crash-reason fidelity; demonitor-after-death flush race). |
| SSL `export_key_materials/4`, `update_keys/2`, canonical `prf/5` (resolved) | `dreamvm-bif-ssl` | Design A landed: reader-mediated control path, a per-socket control channel serviced by whoever owns the read half (active reader / parked passive recv / the control future when idle), `select!`ing between reads. recv moved off `read_exact` to a cancel-safe loop so servicing loses no bytes; recv/send proven un-regressed (183 ssl tests + existing differentials). | Differential-locked: `export_key_materials` byte-identical to OTP on both TLS1.3 and TLS1.2, both roles, with/without RFC5705 context (`ssl_export_key_materials_diff`); `prf/5` equals OTP exporter; `update_keys/2` cross-impl rekey round-trips on TLS1.3 (`ssl_update_keys_diff`). Matched OTP's version-dependent return shape (`{ok,[Bin]}` TLS1.3 vs `{ok,Bin}` TLS1.2). One deliberate deviation on an OTP bug; see Intentional deviations below. |
| SSL `transport_accept` un-fold + staged handshake (resolved) | `dreamvm-bif-ssl` | DREAM folded the TLS handshake into `transport_accept` (a latent OTP divergence: OTP's `transport_accept` is TCP-only), so `{handshake,hello}` could not pause. | Un-fold (standalone parity fix): `transport_accept` = TCP-accept + ClientHello pause (Handshaking socket), `handshake/1,2,3` completes it, same resource swaps in place to Connected (stable rref); owner-EOL reaps paused sockets. Staged handshake: `handshake(TSock,[{handshake,hello}])` returns `{ok, Ext}` (bounded-partial Ext: `{sni,Host}` + alpn in OTP's real shape, other internal slots omitted, not fabricated); `handshake_continue/2,3` completes with merged opts; `handshake_cancel/1` clean-closes (USER_CANCELED alert is unreachable pre-Connection in rustls' LazyConfigAcceptor; documented clean-close partial, observable is faithful). Client-side `{handshake,hello}` = honest `{error,notsup}` (no rustls lazy connector). Differential-locked `ssl_staged_handshake_diff` (SNI read from Ext, continue completes + payload flows; cancel fails the OTP client) + full ssl suite green. |
| Negative crypto `key_integer()` wrapper inputs (open) | `dreamvm-bif-crypto` public-key and key-agreement paths | OTP's `crypto.erl` runs integers through `ensure_int_as_bin/1` or `format_pkey/2`; `int_to_bin_neg/2` emits minimal two's-complement bytes before the native call. DREAM's native public entries currently reject negative integer terms as `badarg`. | Affects `mod_pow/3`, RSA/DSS/EC public-key calls, and DH/EC/Edwards/SRP key generation or agreement wherever the wrapper accepts `key_integer()`. Pinned OTP examples: `crypto:mod_pow(-1,1,257) -> <<255>>`; `crypto:mod_pow(-256,1,257) -> <<2>>`. Close with one canonical wrapper encoder plus differentials that preserve wrapper argument order and mixed-list behavior; do not teach unsigned backend adapters an ambiguous signed interpretation. |
| ODBC (`odbc:connect` returns `undef`) | (no crate) | Needs the `odbcserver` C port program (not a NIF) | Enterprise DB-via-ODBC (MSSQL/Oracle/DB2). Buildable as a native port over unixODBC / the Rust `odbc-api` crate. Not consumer-gate-able. |
| `global:trans` distributed application takeover | `backlog.md` "Triggered" | Deferred "when a rolling-upgrade workflow needs it" | Standard `{distributed, App}` failover/takeover. |
| Common Test breadth (`ct_peer`/`ct_master`, hooks, cover, event handlers) | `backlog.md` "Triggered" | Deferred "when those workflows become release requirements" | CT is a first-class framework real projects run. (Core CT auto-loads; verify + extend.) |
| Crypto exotic tail: SLH-DSA(*), Ed448, brainpool + binary-field EC curves, DSS | `dreamvm-bif-crypto`; ADR 0026 | `notsup` | X448 (resolved): stable `x448` 0.6.0 in the safe-Rust default build, differential-locked on default features via `x448_oracle.rs` KATs. Ed448 does not move: the only pure-Rust RFC8032 signing crate is `ed448-goldilocks 0.14.0-pre.15` (pre-release; stable 0.9 has no signing API), which fails the crypto maturity bar recorded in `Cargo.toml` (security crypto = stable, non-RC/non-pre) and ADR 0026. Ed448 stays on c-openssl, default-on in the shipped binary, so `crypto:sign(eddsa,ed448)` works out of the box; only `--no-default-features`/`dreamvm-native` safe-default keeps it `notsup` until a stable backend ships. SLH-DSA(*) has no mature safe backend, so DEFERRED. brainpool/binary-curve/DSS tail is the c-openssl FEATURE-FLAG. |
| `rand` seeded sequences (resolved) | `dreamvm-bif-erlang` | The register's premise was stale: `exsss`/`exsp`/`exro928ss` were already bit-identical to OTP 29 and the "Xoshiro256++ backing" claim was wrong. The real gap: legacy `exs1024` was aliased to `exs1024s` (bits-based) but OTP's `exs1024` is max-based (`max=>2^64`), different float+int conversion. Fixed as a distinct max-based Alg; `uniform_s/1,2` now byte-identical to OTP for all 8 algorithms (differential-locked `dream_rand_seeded_sequence_diff`). | A follow-on remains (backlog): `uniform_real_s`/`normal_s` on the max-based algos (exs64/exsplus/exs1024) diverge; pre-existing, affects shipped algos, separate from seeded `uniform_s`. |
| Store-only socket options (headline closed; residue classified) | `dreamvm-bif-inet` | The "worse than notsup" kernel-write gap is already closed: classic setopts applies nodelay/keepalive/reuseaddr/linger/tos/ttl/tclass/keep*/user_timeout/sndbuf/recbuf/priority/dontroute/broadcast/reuseport/v6only/recv*/nopush to the live fd (`inet_apply_kernel_opt`); modern setopt already apply-or-rejects with OTP's structured `invalid`. | Enumerated residue: `buffer` (faithful, OTP's is userspace too), `delay_send` (perf hint, getopts round-trips) are not gaps. Genuine follow-ons (backlog): `{deliver, port}` active-mode shape (`{S,{data,Data}}` vs `{tcp,S,Data}`), fix is in `dreamvm-resources` delivery layer, cross-crate; `high/low_watermark` busy-port backpressure + modern `netns`, design-gated (need a backpressure model / privileged `setns`). `debug` trivial/acceptable. |
| Stacktrace return-address line off-by-one (resolved) | `dreamvm-interp` | Non-top `call from` frames were attributed to the line after the call site (the raw return address) instead of the call line. | Fixed: the return-frame walk resolves the line at `return_ip - 1` (OTP's `gather_stacktrace` CP-1 convention, `beam_common.c`), threading a separate `line_ip` so MFA resolution keeps the raw `return_ip`; the top raise-site frame is exempt (unchanged). LineMap was already correct; only the lookup ip was wrong (no loader change, no trace-path collision). Differential-locked `dream_stacktrace_call_line_diff` (byte-identical caller-frame lines vs OTP; top frame un-regressed). Fixes wrong line numbers in every multi-frame exception/diagnostic. |
| eldap 2nd sync op wedges under escript/`-eval` (boot-eval); no current reproducer | `dreamvm-sched` `boot_executor` | When the run queue goes **fully** quiescent between two round-trips of a multi-step operation, drain detection reads "nothing runnable" as "run queue done" and declares the driver wedged ("driver wedged after the run queue drained"), on the escript/`-eval`/`-run` boot path only; not the daemon's `Scheduler::run`. | Found by the eldap VERIFY sweep: open+bind succeed, the 2nd sync op (search/close) wedges. eldap protocol/encode is parity, so this is a boot-eval scheduler bug, and escripts doing multi-op network sequences hang. **There is no automated reproducer.** A second route was briefly reported through `httpd_https_diff` and bisected to the `transport_accept` un-fold; that no longer holds. The bisect ran on a tree carrying a locally written adaptation to erly's stack-safe `Term` `Drop`, which has since been replaced by the upstream adaptation, and on the current base `httpd_https_diff` passes standalone in ~12.2s across three runs and inside a full 12150-test workspace sweep. Treat the un-fold attribution as withdrawn, not merely unreproduced. **The un-fold stays regardless**: OTP's `transport_accept` genuinely is TCP-only, so reverting reintroduces a documented divergence. Reproducing the eldap route needs a live two-op LDAP sequence under escript; the existing eldap tests cover BER encoding and the bind round-trip only, and both pass. |

### VERIFY: proven parity by differential test

Expected to work (auto-loaded from the real OTP `.beam` over native substrate,
no C NIF/driver blocker) but absent from the acceptance/differential suite: the
highest "I assumed it worked" risk. All targets are now proven parity by a
differential test; none was a real app-level gap.

- `inets`/`httpc` plain-http (`dream_inets_httpc_diff`); launcher flags
  `+K`/`+M*`/`+B*` accept-and-ignore (`dream_launcher_emu_flags_diff`).
- `eunit` engine (`dream_eunit_*`); `ftp` client (`dream_ftp_*`);
  `common_test` end-to-end core (`dream_common_test_suite_diff`); `asn1`
  aligned+unaligned PER runtime (`dream_asn1_per_runtime_diff`, closing the
  BER-via-TLS edge); `snmp`/`megaco` (agent GET/SET, snmpc MIB compile, megaco
  session over the pretty-text encoder fallback, no flex NIF).
- `eldap`: open + `simple_bind` + BER encode are byte-identical to OTP
  (`dream_eldap_*`). The protocol/encode layer is parity; a boot-eval scheduler
  wedge (see ADDRESS above) blocks the second sync op in an escript. That is a
  scheduler bug, not an eldap gap.

Two real bugs surfaced by the VERIFY sweep are tracked as ADDRESS rows
(stacktrace line off-by-one; eldap 2nd-op boot-eval wedge).

### FEATURE-FLAG: opt-out capabilities (default-on in the shipped binary)

Per the parity principle, the C-backend flags are default-on in the shipped
`dreamvm` binary (opt-in at the `dreamvm-native` crate level; lean build via
`--no-default-features`). wx is the exception: a genuine host-capability gate,
not a default.

| Item | Where | Shape |
|---|---|---|
| `re` PCRE2-only constructs (`\X` graphemes, `(?R)`/subroutines, `(?(DEFINE))`, dupnames, CR/`\R` newline modes) | `dreamvm-bif-erlang` `re_pcre2.rs`; `c-pcre2` (default off); ADR 0027 | Default `fancy-regex` engine is oracle-verified byte-identical for everything it accepts, including backreferences + lookaround. The C-only tail is served byte-for-byte by the libpcre2 backend, default-on in the shipped binary per the settled policy (ADR 0021 gate). |
| c-openssl exotic crypto (brainpool/binary curves, DSS, SRP, RSA-X9.31) | `dreamvm-bif-crypto`; ADRs 0026/0027 | Additive backend for the exotic tail, default-on in the shipped binary per the settled policy (ADR 0021 gate). X448 moves to the native safe-Rust default (stable `x448` crate); Ed448 stays on c-openssl because its only pure-Rust signing backend is pre-release and fails the recorded maturity bar (`Cargo.toml` + ADR 0026). c-openssl therefore covers Ed448, brainpool/binary-field curves, DSS, RSA-X9.31, and SRP (which additionally needs a constant-time modexp backend). |
| **wx** (+ `observer`/`debugger`/`et`/`reltool` GUI frontends riding it) | `backlog.md` L582 | See below. The GUI frontends ride the wx flag; the backends (`observer_backend`, `et_collector`, `reltool_server`, core `erl_debugger`) already auto-load and work. |

#### Settled policy: full parity by default

See [Configuration defaults](stewardship/posture.md). The shipped `dreamvm`
binary enables `c-pcre2` and `c-openssl` so `re` and `crypto` cover the exotic
PCRE2 / OpenSSL tail out of the box, the same default-to-capable rule that puts
`unsafe-jit`, the arena, jemalloc, and the embedded OTP bundle on (ADR 0024).
Implementation is ADR-gated, not a bare Cargo edit:

- ADR 0021 necessary-FFI adjudication for the c-backend default flip (the CLI
  manifest flags the flip as gated on it); static-link libpcre2 + OpenSSL for
  the single-binary distribution; add them to the from-source build
  prerequisites and the preflight check.
- Move the safe-Rust-backed algorithms to the native default first
  (Ed448/X448 via RustCrypto), shrinking what `c-openssl` covers to the
  genuinely C-only tail (brainpool/binary-field curves, DSS, SRP, RSA-X9.31).
- The `dreamvm-native` embedding crate keeps a compiles-anywhere default (no
  forced C toolchain) with a `full` opt-in for the C tail and a `safe` opt-out
  (no `unsafe-jit`). An embedder's `cargo build` must not hard-fail for a
  missing system lib, and the shipped binary carries the full tail regardless.
- Lean / safe is the opt-out: `--no-default-features` yields a pure-Rust build.

#### wx detail

The backlog entry ("add wx bindings only for a product consumer and a deliberate
runtime-integration design") is the red-flag phrasing this register exists to
catch; it should be rewritten to a feature-flag framing. The honest cost is
large, and it is not "flip the bundled `.beam` on":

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

Disposition: FEATURE-FLAG opt-in behind a dedicated ADR plus native `wxe`
design, scheduled as real work, not deferred until a consumer asks and not
misrepresented as a packaging toggle. For a typical headless server/library
project it is not a "just works" blocker (many teams use `observer_cli`, a
pure-Erlang TUI that would auto-load, worth verifying as the batteries-included
observability answer).

### DEFERRED: genuine external constraints

| Item | Where | Reason (verified) |
|---|---|---|
| TLS 1.2 renegotiation; session-ticket export/replay (`{use_ticket,_}`); `{reuse_session, Ref}`; 0-RTT | `dreamvm-bif-ssl` | rustls 0.23 deliberately omits 1.2 reneg and keeps the ticket/PSK (`Tls13ClientSessionValue`) `pub(crate)`, so the resumption secret is structurally unreachable without forking rustls. Auto resume + `{reuse_sessions,_}` do work, so most clients resume. Investigate a rustls-upstream path if a real project needs manual tickets. |
| SLH-DSA; Argon2 raw-version edge | `dreamvm-bif-crypto` | No mature safe-Rust SLH-DSA backend; RustCrypto Argon2 models only versions 16/19 (DREAM is exact for those). |
| `erl_debugger` deep frame / x-register inspection (`stack_frames/2`, `peek_xreg/3`, `xregs_count/1`, `+beam_debug_info`, `breakpoints`) | `backlog.md` | Real substrate prerequisite (retain the x-reg snapshot + executable-line table). ADDRESS on its own merits when the debugger substrate is built; not consumer-gated. Listed here as a genuine infra prerequisite, not a defer-until-asked. |
| `length/1` (and gc_bif-form BIFs) non-trapping | `dreamvm-bif-erlang` | Value is correct; only reduction-fairness differs on huge lists. Needs a generic `gc_bif` result-continuation seam. Not BEAM-value-visible. |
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

### Intentional deviations: DREAM diverges deliberately

BEAM-compat is the rule; this is the one consciously-chosen exception where DREAM
does not match OTP because OTP's behaviour is a bug, not intended semantics. The
deviation is documented in code, differential-locked to pin it, and reported
upstream. Recorded here rather than decided silently: it touches the BEAM-compat
non-negotiable.

- `ssl:update_keys/2` on a TLS1.2 socket. OTP 29.0.1 crashes the caller (no
  version guard; gen_statem exit) despite `update_keys/2` being documented
  "TLS-1.3 Only". DREAM returns a clean `{error, not_supported}` and keeps the
  connection usable, favouring resilience over bug-for-bug replication of an
  upstream crash. Differential
  `ssl_update_keys_diff::update_keys_tls12_dream_declines_gracefully_where_otp_crashes`
  pins it; recorded in `upstream-issues.md`. Reversible pre-1.0 if the
  maintainer prefers strict bug-for-bug.

### STALE-DOC: already parity, doc cleanup only

Already parity; a doc or comment said otherwise. All landed. Row cleanup:
compat-matrix `dets`/`erlang:error/3`/`bs_get_integer2` rows, the `system_info`
ns `TODO(F6)` comment, the distribution "at v0.3" ETF label, the ETS
ordered_set concat comment, and the asn1 `decode_per`/`encode_per` reason. The
`tls.rs:4346` `verify_fun`/`sni_fun` stale note landed: both are implemented
(verify_fun.rs; sni_fun pauses at ClientHello and applies the fun on the VM).

### Open work and follow-ons

The remaining open deviations, highest-value first. All are filed with plans or
reasons in `backlog.md`; none is consumer-gated.

1. Boot-eval drain-detect wedge (`dreamvm-sched` `boot_executor`): a multi-step
   network sequence in an escript wedges when the run queue goes fully quiescent
   between round-trips. The daemon is architecturally clean; escripts doing
   multi-op network sequences hang. The first task is a reproducer, because
   there is currently none: the eldap route was observed by hand during the
   VERIFY sweep and the `httpd_https_diff` route was withdrawn (see the table
   row). Write a live two-op LDAP sequence under escript and confirm it wedges
   before attempting a fix; a fix developed against no failing test proves
   nothing. Unblocked (proc-flags freed `sched`).
2. c-backend full-parity-by-default flip: ADR 0021 necessary-FFI adjudication
   plus static-link libpcre2/OpenSSL plus preflight-prereq plus move
   Ed448/X448-safe to the native default. Decided (FEATURE-FLAG section and
   `stewardship/posture.md`), not yet implemented; realises the settled
   full-parity-by-default policy.
3. Dedicated parity-feature lanes (RED spec and/or plan filed): unix datagram
   sockets (`#[ignore]` RED spec on main + surface map), per-socket op queues,
   proper SCTP (`gen_sctp`), `{deliver, port}` active-mode shape.
4. Large / niche (maintainer priority call): ODBC (`odbcserver` port program),
   `global:trans` distributed takeover, Common Test breadth
   (`ct_peer`/`ct_master`/hooks/cover).
5. Small edges (backlog): port-monitor DOWN crash-reason + demonitor-race,
   `SO_LINGER {true,0}` RST-on-close, `rand` `uniform_real_s`/`normal_s` on
   max-based algos, `file:sendfile/2` `#Ref`, `socket:sendfile` nowait +
   AF_UNIX, `async_dist` `busy_dist_port` monitor-arm, release
   `bin/<app>`/`heart`/`run_erl`.
6. Genuine DEFERRED (rustls/backend/substrate constraints) and FEATURE-FLAG
   (wx needs a dedicated ADR plus native `wxe` port): unchanged; see those
   sections.
