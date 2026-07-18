# OTP parity gaps and deferrals

Every known way DREAM's behaviour differs from the pinned OTP (29.0.1), why, and
what we intend to do about it. This is the deviation register; the per-module
coverage snapshot is [`beam-compat-matrix.md`](beam-compat-matrix.md).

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
| Unix-domain (`local`) sockets | `dreamvm-bif-inet` | `gen_tcp`/`gen_udp`/`socket` `{local,Path}` unimplemented; OTP supports it | Real apps talk to Postgres/containerd/systemd over unix sockets. No impossibility given. Highest "fails out of the box" risk. |
| `socket:sendfile` | `dreamvm-bif-inet` | unimplemented; OTP succeeds | Phoenix/Plug static-file + large-download paths use it. |
| Per-socket operation queues (concurrent readers race) | `dreamvm-bif-inet` | DREAM doesn't model OTP's per-socket op serialization | Observable concurrency divergence, not perf-only. |
| Receive failure collapsed to `closed` | `dreamvm-bif-inet` | loses `econnreset`/`etimedout`/partial-data | Wrong error reason vs OTP. |
| SCTP / `gen_sctp` | `backlog.md` "Triggered" | deferred "if the reference build gains SCTP" -- **the trigger already fired**: the 2026-07-16 rebuilt pinned NIF reports sctp; a capability-shape differential already fails on this host | Re-verify against the rebuilt NIF; at minimum stop diverging on `socket:supports` sctp. |
| Release-layout tools: `heart`, `run_erl`, `to_erl`, `erl_call`, `erts-<ver>` shims, `OTP_VERSION` | `backlog.md` "Triggered" | deferred "when external release tooling requires them" | `mix release` / `rebar3 release` boot scripts depend on these; "releases just work" is a headline path. |
| VM launcher flags `+K`, `+M*` (and `+Bd/+Bi/+Bc`) | `backlog.md` "Triggered" | deferred "when a real launcher needs them" | Stock `vm.args`/launchers pass `+K true` and `+M*`. Minimum bar: accept-and-ignore, never hard-error. (VERIFY current behaviour first.) |
| `async_dist` and `sensitive` process flags | `dreamvm-process` | stored + reported by `process_info` but **not applied** | Silent divergence (violates loud-not-silent): `sensitive` doesn't suppress trace/crashdump payloads; `async_dist` doesn't change dist send-suspension. |
| `apply_fun` recursion capped at 256 -> `system_limit` | `dreamvm-interp` | needs a full continuation trampoline | OTP-scale recursive closure chains that succeed on OTP raise `system_limit`. Bounded fix. |
| `is_alive/0` reads a cookie-store proxy | `dreamvm-bif-erlang` `lifecycle.rs:779` | not process-aware; wrong in the "cookie seeded, node name unset" window | Cheap: thread the real node name into the BIF. |
| `phash2` on a DREAM resource/ref returns constant `0` | `backlog.md` | total hash collision for sharding on such terms | Small, OTP-visible. |
| Port `monitors` / `monitored_by` return empty | `dreamvm-port` | `erlang:monitor(port, P)` observers not reported | Small parity gap (distinct from `erl_ddll`, which is out-of-domain). |
| Standalone `dets` scan (`select`/`match`/`foldl`/`traverse`/`select_delete`) | compat-matrix line 76 | matrix says "bad_object ... under investigation" | **Conflicting evidence** -- a differential lock (`dream_dets_advanced_diff.rs`) covers these vs OTP 29.0.1 and passes, suggesting the matrix row is STALE. Resolve with a one-line live check (`dets:select`), then either fix the row or fix the scan. |
| SSL `export_key_materials/4`, `update_keys/2`, canonical `prf/5` | `dreamvm-bif-ssl` | return `notsup` | **Substrate follow-on (ADDRESS on its own merits; not consumer-gated).** rustls 0.23.40 DOES expose the right primitives (`ConnectionCommon::export_keying_material` RFC5705 for both TLS1.2/1.3, + `refresh_traffic_keys`) -- confirmed. The blocker is DREAM-side and *not* a small patch: `tokio::io::split` hands the read half (with the live `Connection` behind a 2-share `BiLock`) to a detached active-mode reader (resource.rs:1113), so no `&Connection`/`&mut Connection` is reachable for a control BIF. Needs **Design A: reader-mediated control path** -- the reader owns the unsplit stream and services export/update/refresh over a channel between reads (concurrency + differential burden). Design B (KeyLog + hand-rolled exporter) is inferior: duplicates rustls, has a TLS1.2 `server_random` export gap, and does nothing for `update_keys`. Scoped follow-on, not a mid-parity-lane rewrite. |
| SSL staged handshake (`handshake_continue/cancel`, `{handshake, hello}`) | `dreamvm-bif-ssl` | DREAM completes handshake at accept | **Rides the same reader/handshake-pause substrate as the export follow-on above** -- schedule together. Partial precedent exists: `sni_fun` already pauses at ClientHello on the VM (verify_fun.rs). Used by SNI-based cert selection / mid-handshake gating. |
| ODBC (`odbc:connect` -> `undef`) | (no crate) | needs the `odbcserver` C **port program** (not a NIF) | Enterprise DB-via-ODBC (MSSQL/Oracle/DB2). Buildable as a native port over unixODBC / the Rust `odbc-api` crate. Not consumer-gate-able. |
| `global:trans` distributed application takeover | `backlog.md` "Triggered" | deferred "when a rolling-upgrade workflow needs it" | Standard `{distributed, App}` failover/takeover. |
| Common Test breadth (`ct_peer`/`ct_master`, hooks, cover, event handlers) | `backlog.md` "Triggered" | deferred "when those workflows become release requirements" | CT is a first-class framework real projects run. (Core CT auto-loads; verify + extend.) |
| Crypto exotic tail: SLH-DSA(*), Ed448, X448, brainpool + binary-field EC curves, DSS | `dreamvm-bif-crypto`; ADR 0026 | `notsup` | **X448 moves to the safe-Rust default** (stable `x448` 0.6.0 meets the recorded maturity bar). **Ed448 does NOT**: the only pure-Rust RFC8032 signing crate is `ed448-goldilocks 0.14.0-pre.15` (pre-release; stable 0.9 has no signing API), which fails the crypto maturity bar recorded in `Cargo.toml` (security crypto = stable, non-RC/non-pre) and ADR 0026. Ed448 stays on **c-openssl** -- default-on in the shipped binary, so `crypto:sign(eddsa,ed448)` works out of the box; only `--no-default-features`/`dreamvm-native` safe-default keep it `notsup` until a stable backend ships. SLH-DSA(*) has no mature safe backend -> DEFERRED. brainpool/binary-curve/DSS tail is the c-openssl FEATURE-FLAG. |
| `rand` seeded sequences not bit-identical to OTP `exsss`/`exsp`/`exro928ss` | `dreamvm-bif-erlang` (Xoshiro256++ backing) | different draws for the same seed | Silent parity break for anyone pinning an algorithm for reproducibility (recorded-seed property tests, deterministic shuffles). OTP's generators are documented deterministic algorithms, portable to Rust -- not a technical wall. Port the three so seeded draws match C BEAM byte-for-byte. Medium effort. |
| Store-only socket options (accepted, no kernel effect) | `dreamvm-bif-inet` (`prim_socket`/`inet`/`gen_udp` rows: "several accepted inet options remain store-only") | option is accepted then silently has no effect | **Worse than `notsup`** -- a divergence with no error, the exact "user hits it and silently walks away" failure mode. Needs a dedicated option-faithfulness pass: apply-or-reject every option, never accept-and-ignore. |

## VERIFY -- expected to work, currently unproven (add a differential)

Auto-loaded from the real OTP `.beam` over native substrate, no C NIF/driver
blocker, but not in the acceptance/differential suite. Highest "I assumed it
worked" risk. None are consumer-gated; none should be marked deferred.

| Item | Note |
|---|---|
| `inets` -- `httpc` / `httpd` | httpc is a very common fallback HTTP client. Pure Erlang over gen_tcp/ssl; should work; **completely unverified**. Top VERIFY priority. |
| `common_test` end-to-end | Large but pure Erlang over ssh/ftp (both present). |
| `eldap`, `ftp`, `snmp`, `megaco`, `eunit` | Pure Erlang over gen_tcp/gen_udp/ssl/crypto; megaco flex-scanner NIF is a perf opt with a working Erlang fallback. |
| `asn1` full aligned/unaligned PER runtime | Core BER/PER proven via the TLS cert path; edge cases unverified. |
| VM launcher flags accept-and-ignore | Confirm `+K`/`+M*` don't hard-error (cheap; protects every launch script). |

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

## STALE-DOC / not-actually-gaps -- cleanup, no behaviour change

- **compat-matrix rows already closed:** `dets` scan ops (differential lock
  exists -- see the ADDRESS caveat above), `erlang:error/3` EEP-54 enrichment
  (`exc.rs`), `bs_get_integer2` on non-byte-aligned binaries (now materialises
  `Repr::BitBinary`). Update the rows.
- **`system_info` `start_time`/`end_time` ns assumption** -- correct for every
  mainstream OTP build (only `--enable-time-unit=us` differs, which DREAM's
  embedded OTP never produces). Reword the `TODO(F6)` comment from "defer until a
  consumer drives it" to "DREAM's runtime is ns by construction".
- **Distribution "unsupported ETF shape at v0.3"** label -- behaviour is faithful
  (only genuinely non-serialisable terms rejected, as OTP would). Drop the stale
  `v0.3` tag.
- **ETS sharded ordered_set concat** comment -- sorts by `OrderedKey` first, so
  order is correct; the comment describes a perf note, not a divergence.
- **`verify_fun`/`sni_fun`** ARE implemented (a stale "defers ... verify_fun"
  note at `tls.rs:4346` is scoped to the reuse-session bridge only).
- **asn1 `decode_per/3`/`encode_per/2`** "no consumer" note -- target is moot
  (not `asn1rt_nif` exports; schema-driven PER runs as native Erlang). Fix the
  misleading reason.

## Structural recommendation -- close the consumer-gating loophole

**ADR 0005**, CLAUDE.md, and `stewardship/scope-and-completeness.md` already ban
consumer-gating -- ADR 0005 requires a deferral reason that is "*not* 'No internal
consumer yet' and *not* 'we'll get to it later'". The bar is not new to DREAM;
the audit's job was to catch violations of it. But `backlog.md`'s **"Triggered
work"** section reopens it:
a measurement/workload trigger is legitimate for *performance* work and invalid
for *parity*. **Recommend scoping the "Triggered work" preamble to explicitly
exclude OTP-parity surface**, and the same guard on `goals-and-non-goals.md`'s
"speculative extension points" clause (fine for internal API surface; must not be
read to cover parity).

## Suggested v0.8 order

1. Unix-domain sockets + `socket:sendfile` (most likely to fail a real app out of the box).
2. Re-verify SCTP against the rebuilt pinned NIF (deferral premise is stale; a differential already fails on this host).
3. Release-layout tools (`heart`/`run_erl`/`to_erl`/`erl_call`) -- "releases just work" is a headline path.
4. Verify launcher flags (`+K`/`+M*`) accept-and-ignore; verify `inets`/`httpc`.
5. `async_dist`/`sensitive` silent divergence; `is_alive/0`; `phash2`-on-resource.
6. Stale-doc/comment cleanup (compat-matrix rows, time-unit TODO, ETF-shape label).
