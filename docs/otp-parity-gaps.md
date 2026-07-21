# OTP parity gaps and deferrals

Every known way DREAM's behaviour differs from the pinned OTP (29.0.1), why, and
what we intend to do about it. This is the deviation register; the per-module
coverage snapshot is [`beam-compat-matrix.md`](beam-compat-matrix.md).

## Status -- 2026-07-18

The v0.8 parity push executed this register end to end (rows are marked DONE
inline as they landed; each carries a committed differential).

**Landed + differential-locked:** unix stream sockets + `socket:sendfile`;
X448-to-default; `rand` `exs1024`; `is_alive/0`; `OTP_VERSION` packing;
`erlang:monitor(port,_)` (full 6-step feature); the TLS post-handshake control
substrate (`export_key_materials`/`update_keys`/`prf`, TLS1.2+1.3); `sensitive`
+ `async_dist` process flags; modern-socket recv error reasons; the stacktrace
call-line off-by-one; the `tls.rs` verify_fun stale note.

**All VERIFY targets proven already-parity** (differential-locked): inets/httpc,
launcher flags, eunit, ftp, common_test, asn1 aligned+unaligned PER, snmp,
megaco, eldap protocol/bind.

**Register premises corrected to already-parity/already-closed** -- the audit's
own one-liners needed the same ground-truth scrutiny as the deferrals:
`is_alive` (overstated), `phash2`-on-resource (already fixed), the named `rand`
algos (already bit-identical), `dets` scan, SCTP caps (NIF not built with sctp
on this host), store-only options (kernel-write gap already closed by
`cc69dc910`).

**In flight:** none -- the push is parked at a clean stopping point. (The SSL
`transport_accept` un-fold + staged handshake landed last: `725e5322d` /
`41deda504` / `8a7732912`.)

**One intentional deviation** flagged for the maintainer (see the section below):
`ssl:update_keys/2` on TLS1.2 (OTP crashes; DREAM returns a clean error).

**What's left:** see "Remaining work, prioritized" at the end -- all filed with
plans/reasons, none consumer-gated. Highest-value: the **eldap boot-eval
scheduler wedge** (a real escript bug) and the **c-backend full-parity-by-default
flip** (ADR 0021, decided but not implemented).

## The bar (v0.8)

v0.8's goal is that almost everyone's Erlang / Elixir / Gleam project **just
works out of the box** on DREAM. Full OTP parity is the target. A deviation is
only acceptable when it is one of:

- **Impossible / serious compromise** — a genuine external constraint (an
  upstream Rust library cannot express it, or matching OTP would compromise the
  safe-Rust posture or another non-negotiable).
- **Out of domain** — a durable ownership boundary (external client libraries,
  arbitrary C-NIF / `.so` loading, hostile-tenant isolation, C-BEAM internals).
- **Trivial minutiae** no realistic OTP build or project can observe.
- **Feature-flag opt-in** — a heavy or host-dependent optional (a GUI toolkit)
  that ships present-but-off, enabled deliberately; *not* deferred until a
  consumer appears.

**"No consumer yet" / "later" / "when a workload needs it" is not a valid reason
to defer parity.** DREAM is a framework/library: it cannot wait for consumers,
and a user who hits a missing OTP feature does not file a bug -- they have a bad
experience and quietly leave. Consumer/workload/measurement triggers are legit
for *performance* work; for *parity* they are a red flag.

**Defaults are the maximally-capable, full-parity experience most people want; a
"safe" / lean build is the opt-out an advanced user compiles for themselves.** The
shipped `dreamvm` binary already defaults `unsafe-jit`, `unsafe-arena`, jemalloc,
and the embedded OTP/Elixir bundle on (ADR 0024); opt out with
`--no-default-features`. Full parity follows the same rule -- see the settled
c-backend policy in the FEATURE-FLAG section. Advanced-customization knobs are
welcome; they just aren't the default.

Status legend: **ADDRESS** (close it for v0.8) · **VERIFY** (expected to work,
unproven -- prove with a differential) · **FEATURE-FLAG** (present, opt-in) ·
**DEFERRED** (genuine reason, stated) · **OUT-OF-DOMAIN** (durable) ·
**STALE-DOC** (already parity; a doc says otherwise).

## Working method (per item)

Work items one at a time, following the "Suggested v0.8 order" at the end unless
evidence changes it. For each:

1. **Confirm against ground truth first.** Read the behaviour in
   `~/github/erlang/otp/` (pinned 29.0.1) and the current DREAM code before
   assuming the register's one-liner is complete -- the register condenses a
   larger audit and a stated reason is never trusted on its face.
2. **Write the failing differential first** (real `.beam` / escript vs live OTP,
   `LANG=C.UTF-8`) so the gap is proven before the fix and the fix is proven
   after. A test that would have passed without the change proves nothing.
3. **Fix, then `just gate`** (grep the real output; `cargo fmt --check --all` as
   the terminal step), then commit one cohesive change. Local commits only --
   never push (the maintainer pushes on their own cadence).
4. **VERIFY items** may just need the differential: if it passes, the item was
   already parity -- record that and move on; if it fails, it becomes ADDRESS.
5. **STALE-DOC items** are doc/comment edits only, no behaviour change.

Track progress by deleting/annotating rows as they land (this is a live register,
not an archive). A landed ADDRESS item's evidence lives in its differential test
and commit, not here.

---

## ADDRESS -- accidentally-missed or consumer-gated parity to close for v0.8

| Item | Where | Why it diverges | Notes |
|---|---|---|---|
| Core `LOCAL_EXT` and `term_to_binary(Term, [local])` | `dreamvm-etf` / `dreamvm-bif-erlang` | OTP tag 121 prefixes a VM-local block hash and compresses nested local node identities; DREAM's generic decoder rejects it, and `term_to_binary/2` has no `[local]` mode. Resource payload recovery does not depend on this tag. | ADDRESS as its own core ETF design: validate the VM-local hash and reconstruct the compressed node/creation representation without weakening ordinary ETF. Rustler Env decoding returns `None` for these bytes until the core format exists. |
| Safe `EXPORT_EXT` active-code-index entries | `dreamvm-bif-erlang::term_to_binary` / `ExportRegistry` | DREAM's safe decoder recognizes builtins and currently loaded exports. OTP safe decode first consults the active export table, whose entries include inactive error-handler stubs and are not a loaded-function liveness predicate. Ordinary/trusted decode may then get or create a stub in the staging table. | Preserve the probed ordering: an unknown safe decode fails; trusted decode stages a stub; the next successful code-index commit makes it safe-visible while `function_exported/3` remains false. A successful `on_load` promotes a callback-created stub immediately. A failed `on_load` leaves such a stub staged for the next unrelated successful commit, while missing imports were already registered by the first validated staging commit and are immediately safe-visible. Delete/purge does not remove the entry. Keep the table per VM. |
| Resource magic-reference recovery through ordinary ETF | Rustler resource domain / ETF runtime integration | OTP's ordinary `NEWER_REFERENCE_EXT` encoder saves a weak magic-reference association and same-VM decode looks it up; `LOCAL_EXT` is not involved. DREAM encodes the reference identity but currently loses its opaque `ResourceArc` payload on decode. | Add a per-VM weak recovery table with OTP's lifetime boundary: a live local payload recovers, a dead entry becomes an ordinary reference, and bytes decoded by another VM never acquire the payload. The binary must not keep the resource alive. |
| Unix-domain (`local`) **datagram** sockets (`gen_udp`/`socket` SOCK_DGRAM) -> dedicated follow-on | `dreamvm-bif-inet` | stream `gen_tcp` `{local,Path}` is DONE (`e20a877df`); `gen_udp` `{local,Path}` still returns `eafnosupport`. On inspection this is NOT bounded: `udp.rs` is inet-hardcoded down to the recv RESULT TYPE (`ReceivedDatagram = (SocketAddr,...)`, active-reader, connected/local_addr all `SocketAddr`). | Deferred to a dedicated lane with a full inet-UDP regression run (invasive change to a critical, extensively-differential-tested path -- multicast/ancillary/active/connect/getstat). Concrete `UdpBacking`/`DatagramPeer` implementation plan recorded in backlog. Real use: syslog `/dev/log`, systemd sd_notify. |
| `socket:sendfile` blocking path -> **DONE** | `dreamvm-bif-file` + `dreamvm-bif-inet` | Cross-crate fix landed (`25455b20e`) per the decided design: shared fd-handle in the lower `bif-inet` crate; `prim_file:internal_get_nif_resource/1` (file) constructs it, `prim_socket:sendfile/5` (inet) runs a safe `rustix` `sendfile(2)` on the reactor (async trap, no block_on). Differential-locked (`dream_socket_sendfile_diff`: whole/partial/large multi-chunk, peer bytes checksummed vs OTP 29.0.1). | **Remaining follow-on (backlog):** the nowait/`{select,_}` async path (`prim_socket:sendfile/4`) with partial-send continuation; and `socket:sendfile` over a *modern* `socket:open(local,...)` AF_UNIX socket (modern-socket AF_UNIX is itself unimplemented). Blocking path over TCP + classic sockets is the common case (Phoenix/Plug static-file). |
| Per-socket operation queues (concurrent readers race) -> scoped substrate follow-on | `dreamvm-bif-inet` | OTP's esock serializes same-class ops per socket (reader/writer/acceptor "current + queue" in `prim_socket_nif.c`): concurrent readers are strictly ordered, only the head is woken. DREAM arms readiness for ALL waiters, so they race on the nonblocking retry. | Observable only under CONCURRENT same-socket readers/writers (uncommon -- most designs have one owner per socket). Fix = per-socket per-class wait queue in `PrimSocketRegistry` (arm only the head; promote next on completion/cancel) -- a real substrate addition, its own lane. Backlog. |
| Receive failure collapsed to `closed` -> **DONE** | `dreamvm-bif-inet` | Modern `socket:recv` collapsed every read failure to `{error,closed}`; now splits `Eof(partial)` vs `Error(reason,partial)` with the real errno (via `io_reason`), building `{error,Reason}` / `{error,{Reason,Data}}` like OTP `recv_check_fail` + `socket.erl` `recv_error/2`. | Landed `0277985a6`, differential-locked `dream_socket_recv_reason_diff` + a unit test driving a real kernel RST -> `econnreset`. Adjacent follow-on (backlog): `close` ignores `SO_LINGER {true,0}` (tokio split write-half sends graceful FIN on drop, never RST). |
| SCTP / `gen_sctp` -> build-dependent capability plus proper-support follow-on | `dreamvm-bif-inet` | OTP's esock NIF reports SCTP from its compile-time `HAVE_SCTP`, so pinning OTP 29.0.1 alone does not pin `socket:supports()` / `is_supported(sctp)`: builds without SCTP report `false/false`, while the current development-host build reports `true/true`. DREAM truthfully reports `false/false` until its native socket host implements SCTP, making an SCTP-enabled reference a known capability divergence rather than a product regression or a reason to advertise unsupported behavior. | `dream_socket_sctp_caps_diff` requires OTP's pair to be coherent, locks exact parity for an OTP build without SCTP, and locks DREAM to truthful `false/false` for an enabled OTP build. Real support still needs `socket:open(inet,seqpacket,sctp)` (OTP `{ok,_}` vs DREAM `{error,{invalid,{type,seqpacket}}}`) plus `gen_sctp:open/1` (OTP `eprotonosupport` vs DREAM `eafnosupport`). |
| Release-layout tools -> mostly a MODEL clarification | `dreamvm-cli` | DREAM boots releases NATIVELY via `dreamvm daemon --release-root <rel>` (proven by `dream_mix_release_embedded_boot`), which REPLACES the generated `bin/<app>` wrapper -- so `erts-<ver>/bin/erl`, `run_erl`, `to_erl`, `heart`, `erl_call` are NOT invoked on the native path. **`OTP_VERSION` -> DONE** (`01be2086f`: was the one hard-error, now packed into the embedded OTP + differential-locked). The rest is ONE coherent secondary surface: running the generated `bin/<app>` shell wrapper DIRECTLY (impersonating OTP's `bin/`+`erts-<ver>/bin/` tool layout). Split into 3 backlog follow-ons: (1) `bin/<app>` direct execution [medium: launcher/PATH plumbing -- busybox multi-call + native `cluster rpc/ping` already exist], (2) `heart` real watchdog [substrate], (3) `run_erl`/`to_erl` PTY [substrate]. Not consumer-gated; scheduled work. |
| `async_dist` and `sensitive` process flags -> **DONE** | `dreamvm-process` | Both were stored+reported but applied to nothing (silent divergence); now applied. | **`sensitive`** (`0c1e05a8d`): trace flags masked to 0 at every emission gate, `process_info` scrubs `messages`/`dictionary`/`{dictionary,Key}` (mq_len stays truthful) -- differential-locked `dream_sensitive_flag_diff` byte-identical to OTP. Crashdump: no-op (DREAM captures no payloads). **`async_dist`** (`e69db3f8d`): an async_dist sender is never parked at the dist-busy suspend seam (`suspend_on_dist_port`), matching OTP's `ignore_busy` -- mechanism-proven (`async_dist_sender_is_not_suspended_by_busy_dist_port`; a full hermetic differential needs a saturated 2-node link, headless-fragile). Minor nuance (backlog): the `busy_dist_port` system_monitor arm isn't async_dist-gated -- niche, not suspension-relevant. |
| ~~`apply_fun` recursion capped at 256~~ -> **VERIFY-passed** | `dreamvm-interp` | The 256 `APPLY_FUN_MAX_DEPTH` guard is UNREACHABLE by scheduler-run Erlang: local closures dispatch in-loop via `call_fun`; HO BIFs and external `fun M:F/A` trampoline through the resumable native path (stack unwinds between levels, memory-bound like C BEAM). Only direct `process.apply_fun` callers (SSL verify_fun, Env NIF seam) hit the sync cap, and none produce an OTP-scale chain. Verified DREAM==OTP at depth 20000; differential-locked (`dream_deep_fun_recursion_diff`, `8bf6238c7`). No fix needed. |
| `erlang:monitor(port, P)` -> **DONE** | `dreamvm-bif-erlang`/`process`/`interp`/`port`/`sched` | Was a real out-of-box crash (`monitor_setup` badarg'd `port`); now the full feature works end-to-end. | Landed all 6 steps (`98b4870db`): PortTable `monitored_by` + pending-DOWN queue drained on every death path, origin-half in `ProcessRareState`, monitor/demonitor intercepted in interp, `process_info(monitors)` emits `{port,P}`/`{port,{Name,node()}}`, scheduler delivers `{'DOWN',Ref,port,Object,normal}`. Differential-locked `dream_port_monitor_diff` (14 observables vs OTP 29.0.1). Ground-truth correction: `monitor(port,Atom)` is a registered-NAME lookup (miss -> ref + immediate noproc DOWN), NOT badarg -- only pid/int targets badarg. No new BIF surface. Two edge follow-ons in backlog (crash-reason fidelity; demonitor-after-death flush race). |
| SSL `export_key_materials/4`, `update_keys/2`, canonical `prf/5` -> **DONE** | `dreamvm-bif-ssl` | Design A landed (`7a98d56c3`): reader-mediated control path -- a per-socket control channel serviced by whoever owns the read half (active reader / parked passive recv / the control future when idle), `select!`ing between reads. recv moved off `read_exact` to a cancel-safe loop so servicing loses no bytes; recv/send proven un-regressed (183 ssl tests + existing differentials). | Differential-locked: `export_key_materials` byte-identical to OTP on **BOTH TLS1.3 AND TLS1.2**, both roles, with/without RFC5705 context (`ssl_export_key_materials_diff`); `prf/5`==OTP exporter; `update_keys/2` cross-impl rekey round-trips on TLS1.3 (`ssl_update_keys_diff`). Matched OTP's version-dependent return shape (`{ok,[Bin]}` TLS1.3 vs `{ok,Bin}` TLS1.2). **One deliberate deviation** on an OTP bug -- see the Intentional-deviations note below. |
| SSL `transport_accept` un-fold + staged handshake -> **DONE** | `dreamvm-bif-ssl` | DREAM folded the TLS handshake INTO `transport_accept` (a latent OTP divergence -- OTP's `transport_accept` is TCP-only), so `{handshake,hello}` couldn't pause. | **Un-fold (`725e5322d`)** -- standalone parity fix: `transport_accept` = TCP-accept + ClientHello pause (Handshaking socket), `handshake/1,2,3` completes it, same resource swaps in place to Connected (stable rref); owner-EOL reaps paused sockets. **Staged handshake (`41deda504`)**: `handshake(TSock,[{handshake,hello}])` -> `{ok, Ext}` (bounded-partial Ext -- `{sni,Host}` + alpn in OTP's real shape, other internal slots omitted, not fabricated); `handshake_continue/2,3` completes with merged opts; `handshake_cancel/1` clean-closes (USER_CANCELED alert is unreachable pre-Connection in rustls' LazyConfigAcceptor -- documented clean-close partial; observable is faithful). Client-side `{handshake,hello}` = honest `{error,notsup}` (no rustls lazy connector). Differential-locked `ssl_staged_handshake_diff` (`8a7732912`; SNI read from Ext -> continue completes + payload flows; cancel fails the OTP client) + full ssl suite green. |
| ODBC (`odbc:connect` -> `undef`) | (no crate) | needs the `odbcserver` C **port program** (not a NIF) | Enterprise DB-via-ODBC (MSSQL/Oracle/DB2). Buildable as a native port over unixODBC / the Rust `odbc-api` crate. Not consumer-gate-able. |
| `global:trans` distributed application takeover | `backlog.md` "Triggered" | deferred "when a rolling-upgrade workflow needs it" | Standard `{distributed, App}` failover/takeover. |
| Common Test breadth (`ct_peer`/`ct_master`, hooks, cover, event handlers) | `backlog.md` "Triggered" | deferred "when those workflows become release requirements" | CT is a first-class framework real projects run. (Core CT auto-loads; verify + extend.) |
| Crypto exotic tail: SLH-DSA(*), Ed448, brainpool + binary-field EC curves, DSS | `dreamvm-bif-crypto`; ADR 0026 | `notsup` | **X448 -> DONE** (landed `b261f6986`: stable `x448` 0.6.0 in the safe-Rust default build, differential-locked on default features via `x448_oracle.rs` KATs). **Ed448 does NOT** move: the only pure-Rust RFC8032 signing crate is `ed448-goldilocks 0.14.0-pre.15` (pre-release; stable 0.9 has no signing API), which fails the crypto maturity bar recorded in `Cargo.toml` (security crypto = stable, non-RC/non-pre) and ADR 0026. Ed448 stays on **c-openssl** -- default-on in the shipped binary, so `crypto:sign(eddsa,ed448)` works out of the box; only `--no-default-features`/`dreamvm-native` safe-default keep it `notsup` until a stable backend ships. SLH-DSA(*) has no mature safe backend -> DEFERRED. brainpool/binary-curve/DSS tail is the c-openssl FEATURE-FLAG. |
| `rand` seeded sequences -> **DONE** | `dreamvm-bif-erlang` | The register's premise was stale: `exsss`/`exsp`/`exro928ss` were already bit-identical to OTP 29 and the "Xoshiro256++ backing" claim was wrong. The real gap (`2f58c4bad`): legacy `exs1024` was aliased to `exs1024s` (bits-based) but OTP's `exs1024` is max-based (`max=>2^64`) -- different float+int conversion. Fixed as a distinct max-based Alg; `uniform_s/1,2` now byte-identical to OTP for all 8 algorithms (differential-locked `dream_rand_seeded_sequence_diff`). | A follow-on remains (backlog): `uniform_real_s`/`normal_s` on the max-based algos (exs64/exsplus/exs1024) diverge -- pre-existing, affects shipped algos, separate from seeded `uniform_s`. |
| Store-only socket options -> headline **CLOSED**; residue classified | `dreamvm-bif-inet` | The "worse than notsup" kernel-write gap is already closed: classic setopts applies nodelay/keepalive/reuseaddr/linger/tos/ttl/tclass/keep*/user_timeout/sndbuf/recbuf/priority/dontroute/broadcast/reuseport/v6only/recv*/nopush to the live fd (`inet_apply_kernel_opt`, `cc69dc910`); modern setopt already apply-or-rejects with OTP's structured `invalid`. | Enumerated residue: `buffer` (FAITHFUL -- OTP's is userspace too), `delay_send` (perf hint, getopts round-trips) -> NOT gaps. Genuine follow-ons (backlog): `{deliver, port}` active-mode shape (`{S,{data,Data}}` vs `{tcp,S,Data}`) -- fix is in `dreamvm-resources` delivery layer, cross-crate; `high/low_watermark` busy-port backpressure + modern `netns` -- design-gated (need a backpressure model / privileged `setns`). `debug` trivial/acceptable. |
| Stacktrace return-address line off-by-one -> **DONE** | `dreamvm-interp` | Non-top `call from` frames were attributed to the line AFTER the call site (the raw return address) instead of the call line. | Fixed (`9ae4ef79d`): the return-frame walk resolves the LINE at `return_ip - 1` (OTP's `gather_stacktrace` CP-1 convention, `beam_common.c`), threading a separate `line_ip` so MFA resolution keeps the raw `return_ip`; the top raise-site frame is exempt (unchanged). LineMap was already correct -- only the lookup ip was wrong (no loader change, no trace-path collision). Differential-locked `dream_stacktrace_call_line_diff` (byte-identical caller-frame lines vs OTP; top frame un-regressed). Fixes wrong line numbers in every multi-frame exception/diagnostic. |
| eldap 2nd sync op wedges under escript/`-eval` (boot-eval) | `dreamvm-sched` `boot_executor` | The second synchronous `gen_tcp`-backed op after a successful op WEDGES when the run queue goes fully quiescent between round-trips ("driver wedged after run queue drained"), on the escript/`-eval`/`-run` boot path only -- NOT the daemon's `Scheduler::run`. | **Found by the eldap VERIFY sweep** (open+bind fine; the 2nd op -- search/close -- wedges). Same family as the known gen_tcp boot-eval quiescence deadlock. eldap protocol/encode is parity; this is a boot-eval scheduler bug. Escripts doing multi-op network sequences hang. Daemon-clean is architecturally implied but not HW-confirmed. |

## VERIFY -- expected to work, currently unproven (add a differential)

Auto-loaded from the real OTP `.beam` over native substrate, no C NIF/driver
blocker, but not in the acceptance/differential suite. Highest "I assumed it
worked" risk. None are consumer-gated; none should be marked deferred.

**All VERIFY targets are now proven parity, differential-locked** -- none was a
real app-level gap:
- `inets`/`httpc` plain-http (`dream_inets_httpc_diff`); launcher flags
  `+K`/`+M*`/`+B*` accept-and-ignore (`dream_launcher_emu_flags_diff`).
- `eunit` engine (`dream_eunit_*`); `ftp` client (`dream_ftp_*`); `common_test`
  end-to-end core (`dream_common_test_suite_diff`); `asn1` aligned+unaligned PER
  runtime (`dream_asn1_per_runtime_diff`, closing the BER-via-TLS edge);
  `snmp`/`megaco` (agent GET/SET, snmpc MIB compile, megaco session over the
  pretty-text encoder fallback -- no flex NIF).
- `eldap`: open + `simple_bind` + BER encode are byte-identical to OTP
  (`dream_eldap_*`). The protocol/encode layer is parity; a boot-eval scheduler
  wedge (below) blocks the *second* sync op in an escript -- that's a sched bug,
  not an eldap gap.

Two real bugs surfaced by the VERIFY sweep are now tracked as ADDRESS rows above
(stacktrace line off-by-one; eldap 2nd-op boot-eval wedge).

## FEATURE-FLAG -- opt-out capabilities (default-on in the shipped binary)

Per the settled defaults policy below, the C-backend flags are **default-on in
the shipped `dreamvm` binary** (opt-in at the `dreamvm-native` crate level, lean
via `--no-default-features`). wx is the exception -- a genuine host-capability
gate, not a default.

| Item | Where | Shape |
|---|---|---|
| `re` PCRE2-only constructs (`\X` graphemes, `(?R)`/subroutines, `(?(DEFINE))`, dupnames, CR/`\R` newline modes) | `dreamvm-bif-erlang` `re_pcre2.rs`; `c-pcre2` (default **off**); ADR 0027 | Default `fancy-regex` engine is oracle-verified byte-identical for everything it accepts, **including backreferences + lookaround**. The C-only tail is served byte-for-byte by the libpcre2 backend, which is **default-on in the shipped binary** per the settled policy (ADR 0021 gate). |
| c-openssl exotic crypto (brainpool/binary curves, DSS, SRP, RSA-X9.31) | `dreamvm-bif-crypto`; ADRs 0026/0027 | Additive backend for the exotic tail; **default-on in the shipped binary** per the settled policy (ADR 0021 gate). **X448** moves to the native safe-Rust default (stable `x448` crate); **Ed448** stays on c-openssl because its only pure-Rust signing backend is pre-release and fails the recorded maturity bar (Cargo.toml + ADR 0026). c-openssl therefore covers Ed448, brainpool/binary-field curves, DSS, RSA-X9.31, and SRP (which additionally needs a constant-time modexp backend). |
| **wx** (+ `observer`/`debugger`/`et`/`reltool` **GUI frontends** riding it) | `backlog.md` L582 | See below. The GUI *frontends* ride the wx flag; the *backends* (`observer_backend`, `et_collector`, `reltool_server`, core `erl_debugger`) already auto-load and work. |

**Settled policy: full parity by default** (see
[Configuration defaults](stewardship/posture.md)). The shipped `dreamvm` binary
enables `c-pcre2` and `c-openssl` so `re` and `crypto` cover the exotic
PCRE2 / OpenSSL tail out of the box -- the same default-to-capable rule that
already puts `unsafe-jit`, the arena, jemalloc, and the embedded OTP bundle on
(ADR 0024). Implementation is ADR-gated, not a bare Cargo edit:

- **ADR 0021 necessary-FFI adjudication** for the c-backend default flip (the CLI
  manifest already flags the flip as gated on it); static-link libpcre2 + OpenSSL
  for the single-binary distribution; add them to the from-source build
  prerequisites and the preflight check.
- **Move the safe-Rust-backed algorithms to the native default first**
  (Ed448/X448 via RustCrypto), shrinking what `c-openssl` covers to the genuinely
  C-only tail (brainpool/binary-field curves, DSS, SRP, RSA-X9.31).
- **The `dreamvm-native` embedding crate keeps a compiles-anywhere default** (no
  forced C toolchain) with a `full` opt-in for the C tail and a `safe` opt-out
  (no `unsafe-jit`) -- an embedder's `cargo build` must not hard-fail for a
  missing system lib, and the shipped binary carries the full tail regardless.
- **Lean / safe is the opt-out**: `--no-default-features` yields a pure-Rust build.

### wx -- the detail

The backlog entry ("add wx bindings only for a product consumer and a deliberate
runtime-integration design") is itself the red-flag phrasing and should be
rewritten to a feature-flag framing. But the honest cost is large, and it is
**not** "flip the bundled `.beam` on":

- wx is a **C-NIF** app (`wxe_nif.c`, `ERL_NIF_INIT`/`enif_*`), so it rides the
  general C-NIF ABI that ADR 0025 makes a permanent non-goal. `load_nif` returns
  `{error,{load,not_supported}}`, so the wx `.beam` are dead without the NIF and
  every GUI frontend raises.
- The binding is ~236 generated `.erl` modules + ~95k lines of generated C++
  glue over the wxWidgets class tree.
- A real opt-in needs **either** a narrow ADR exception to 0025 for a native
  `wxe` port bridging wxWidgets (the ADR-0021 "necessary FFI" precedent),
  **or** a curated Rust GUI backend mirroring the `wxe` surface -- plus
  wxWidgets + a display server at runtime. (This dev host is headless: no
  `wx-config`, no `libwx`, empty `DISPLAY` -- the flag ships off here.)

**Disposition:** FEATURE-FLAG opt-in behind a dedicated ADR + native `wxe`
design, scheduled as real work -- not deferred until a consumer asks, and not
misrepresented as a packaging toggle. For a typical headless server/library
project it is not a "just works" blocker (many teams use `observer_cli`, a
pure-Erlang TUI that would auto-load -- worth verifying as the batteries-included
observability answer). `(*)` `observer_cli` and deep-debugger inspection below.

## DEFERRED -- genuine reason

| Item | Where | Reason (verified) |
|---|---|---|
| TLS 1.2 renegotiation; session-ticket export/replay (`{use_ticket,_}`); `{reuse_session, Ref}`; 0-RTT | `dreamvm-bif-ssl` | rustls 0.23 deliberately omits 1.2 reneg and keeps the ticket/PSK (`Tls13ClientSessionValue`) `pub(crate)` -- the resumption secret is structurally unreachable without forking rustls. Auto resume + `{reuse_sessions,_}` DO work, so most clients resume. Investigate a rustls-upstream path if a real project needs manual tickets. |
| SLH-DSA; Argon2 raw-version edge | `dreamvm-bif-crypto` | No mature safe-Rust SLH-DSA backend; RustCrypto Argon2 models only versions 16/19 (DREAM is exact for those). |
| `erl_debugger` **deep** frame / x-register inspection (`stack_frames/2`, `peek_xreg/3`, `xregs_count/1`, `+beam_debug_info`, `breakpoints`) | `backlog.md` | Real substrate prerequisite (retain the x-reg snapshot + executable-line table). ADDRESS on its own merits when the debugger substrate is built; not consumer-gated -- listed here as a genuine infra prerequisite, not a defer-until-asked. |
| `length/1` (and gc_bif-form BIFs) non-trapping | `dreamvm-bif-erlang` | Value is correct; only reduction-fairness differs on huge lists. Needs a generic `gc_bif` result-continuation seam. Not BEAM-value-visible. |
| Custom `-epmd_module Mod` | `dreamvm-node` | Niche custom-registrar feature; **fails loud** (`CustomEpmdModuleUnsupported`), not a silent wrong result. |
| `min_heap_size` post-GC floor not enforced | `dreamvm-process` | Observable only via GC-timing/`process_info` heap-size edges; behavioural impact tiny. |
| Backward (N-1) OTP stdlib selection | `backlog.md` | Post-1.0, and about running against *older* OTP -- not a current-pinned-parity gap. |
| `prim_inet:open/3,4` -> `{error, eafnosupport}` | `dreamvm-bif-inet` | Port-vs-resource impedance: OTP hands back an `is_port`-guarded linked driver port; a resource-returning shim wouldn't be a usable handle. High-level `gen_tcp`/`gen_udp`/`inet` paths are shadowed natively, so direct callers are rare. Genuine design reason, not consumer-gating. |

## OUT-OF-DOMAIN -- durable boundaries

`erl_interface` / `jinterface` (C/Java client libs for *external* programs, never
loaded in-VM); `erl_ddll` arbitrary `.so` loading (safe-Rust posture, ADR 0025);
the general C-NIF ABI (ADR 0025 non-goal; the reason wx needs a dedicated
exception); hostile-tenant isolation (needs an OS/process boundary); C-BEAM
internal observability -- `runnable_ports`, lock counting, DTrace/SystemTap
(ADR 0016).

## Intentional deviations -- DREAM diverges deliberately (flagged loud)

BEAM-compat is the rule; these are the rare, consciously-chosen exceptions where
DREAM does NOT match OTP because OTP's behaviour is a bug, not intended semantics.
Each is documented in code, differential-locked to pin the deviation, and reported
upstream. **Flag for the maintainer:** these touch the BEAM-compat non-negotiable
and are recorded here rather than decided silently.

- **`ssl:update_keys/2` on a TLS1.2 socket.** OTP 29.0.1 CRASHES the caller (no
  version guard; gen_statem exit) despite `update_keys/2` being documented
  "TLS-1.3 Only". DREAM returns a clean `{error, not_supported}` and keeps the
  connection usable -- resilience over bug-for-bug replication of an upstream
  crash. Differential `ssl_update_keys_diff::update_keys_tls12_dream_declines_gracefully_where_otp_crashes`
  pins it; recorded in `upstream-issues.md`. Reversible pre-1.0 if the maintainer
  prefers strict bug-for-bug.

## STALE-DOC / not-actually-gaps -- cleanup, no behaviour change

All landed. Row cleanup (`b009a6dd2`): compat-matrix `dets`/`erlang:error/3`/`bs_get_integer2`
rows, the `system_info` ns `TODO(F6)` comment, the distribution "at v0.3" ETF label,
the ETS ordered_set concat comment, and the asn1 `decode_per`/`encode_per` reason.
The `tls.rs:4346` `verify_fun`/`sni_fun` stale note landed (`b876dda59`) -- both are
implemented (verify_fun.rs; sni_fun pauses at ClientHello and applies the fun on the VM).

## Structural recommendation -- CLOSED (`a7b46a47a`)

The consumer-gating loophole is closed: `backlog.md`'s "Triggered work" preamble is
scoped to exclude OTP-parity surface (trigger legit for performance only), and
`goals-and-non-goals.md`'s "speculative extension points" clause is scoped to internal
API generalization only -- neither may defer parity. Both cite ADR 0005, which already
bans the "no consumer yet"/"later" reason.

## Remaining work, prioritized

The original suggested order is executed (see Status). What's left, highest-value
first -- all filed with plans/reasons in `backlog.md`, none consumer-gated:

1. **eldap 2nd-op boot-eval scheduler wedge** (`dreamvm-sched` `boot_executor`) --
   the one real remaining bug from the sweep: a 2nd sync network op in an escript
   wedges when the run queue goes quiescent. Daemon architecturally clean;
   escripts doing multi-op network sequences hang. Unblocked now (proc-flags freed
   `sched`).
2. **c-backend full-parity-by-default flip** -- ADR 0021 necessary-FFI
   adjudication + static-link libpcre2/OpenSSL + preflight-prereq + move
   Ed448/X448-safe to the native default. Decided (FEATURE-FLAG section +
   `stewardship/posture.md`), not yet implemented; realizes the settled
   full-parity-by-default policy.
3. **Dedicated parity-feature lanes** (RED spec and/or plan filed): unix datagram
   sockets (`#[ignore]` RED spec on main + surface map), per-socket op queues,
   proper SCTP (`gen_sctp`), `{deliver, port}` active-mode shape.
4. **Large / niche -- maintainer priority call:** ODBC (`odbcserver` port
   program), `global:trans` distributed takeover, Common Test breadth
   (`ct_peer`/`ct_master`/hooks/cover).
5. **Small edges** (backlog): port-monitor DOWN crash-reason + demonitor-race,
   `SO_LINGER {true,0}` RST-on-close, `rand` `uniform_real_s`/`normal_s` on
   max-based algos, `file:sendfile/2` `#Ref`, `socket:sendfile` nowait + AF_UNIX,
   `async_dist` `busy_dist_port` monitor-arm, release `bin/<app>`/`heart`/`run_erl`.
6. **Genuine DEFERRED** (rustls/backend/substrate constraints) + **FEATURE-FLAG**
   (wx needs a dedicated ADR + native `wxe` port): unchanged -- see those sections.
