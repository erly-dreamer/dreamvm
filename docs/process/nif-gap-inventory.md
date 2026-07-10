# NIF gap inventory -- OTP 29 NIF surface vs DREAM native reimpl

Authoritative v0.7 cross-reference of OTP 29.0.1's genuinely NIF-backed surface
against DREAM's native reimplementations. Feeds the `[NIF]` "coverage
completeness" item in `backlog.md` (`# v0.7`). The bar is NO SURPRISES: a gap
only counts if the **mise-pinned OTP 29** build actually SUCCEEDS where DREAM
returns `notsup`/`badarg`/stub. A DREAM honest-`notsup` that matches a
NIF-absent OTP build is parity (COVERED), not a gap.

Regenerate the surface facts on an OTP bump: rerun `cargo xtask bif-gap-sweep`
and re-verify the per-module success rows below with live `-noshell -eval`
probes (see `otp-bump-procedure.md`).

## Method

Three independent lenses, cross-checked:

1. **`cargo xtask bif-gap-sweep`** (interp-aware; consults `INTERP_DISPATCH_BIFS`).
   Scans 60,545 imports across 1,320 OTP `.beam` files for MFAs DREAM neither
   registers nor can autoload. Result: **1 residual** --
   `wxe_util:queue_cmd/16` (out-of-domain wx GUI; `error:undef` on a headless
   OTP 29 build too, not an OTP-succeeds gap). The MFA-*surface* is at parity.
2. **OTP NIF-host enumeration.** `erlang:load_nif` on_load sites in
   `~/github/erlang/otp/lib/*/src` + `erts/preloaded/src`, and the C NIF
   sources under `erts/emulator/nifs/` + `lib/*/c_src/`. These are the modules
   whose runtime behaviour is backed by a real `.so`, so a missing DREAM
   backend degrades to `nif_error` where the `.so`-present OTP succeeds.
3. **Live differential probes** against the mise-pinned OTP 29.0.1 to settle
   "does the pinned build actually succeed here" for the ambiguous surfaces
   (esock, exotic crypto).

The MFA sweep proves *presence* parity; this doc adds *backend* completeness --
the no-surprises bar is runtime SUCCESS, not just a registered MFA.

## The genuine NIF-host surface (load_nif + C `_nif.c`)

| NIF host | C source | DREAM home | Status |
|---|---|---|---|
| `crypto` | `lib/crypto/c_src/*.c` | `dreamvm-bif-crypto` | **PARTIAL** |
| `prim_socket` / `prim_net` / `socket` / `net` | `prim_socket_nif.c`, `prim_net_nif.c` | `dreamvm-bif-erlang` (shadow), `dreamvm-bif-inet` | **PARTIAL** (inet_backend) / **MISSING** (direct API) |
| `asn1rt_nif` | `lib/asn1/c_src/*.c` | `dreamvm-bif-asn1` | COVERED |
| `zlib` | `erts/.../zlib_nif.c` | `dreamvm-bif-erlang::zlib_mod` | COVERED |
| `zstd` | `erts/.../zstd_nif.c` | `dreamvm-bif-zstd` | COVERED |
| `prim_file` | `erts/.../prim_file_nif.c` | `dreamvm-bif-file` + `erly-file-host-core` | COVERED |
| `prim_buffer` | `erts/.../prim_buffer_nif.c` | `dreamvm-bif-erlang::prim_buffer` | COVERED |
| `prim_tty` | `erts/.../prim_tty_nif.c` | `dreamvm-bif-erlang::prim_tty` | COVERED |
| `erl_tracer` | `erts/.../erl_tracer_nif.c` | `dreamvm-bif-erlang` (+ ADR 0016 observability) | COVERED (default tracer); trace-tool attach roadmap open |
| `pubkey_os_cacerts` | `lib/public_key` (OS trust store) | `dreamvm-bif-crypto::cacerts` | COVERED |
| `dyntrace` | `erts/.../dtrace` | -- | COVERED-by-parity (no-op stub unless dtrace-built; pinned OTP `nif_error`s too) |
| `erl_lint` / `v3_core` | compiler NIF accel | -- | COVERED-by-parity (optional accel; pure-Erlang fallback SUCCEEDS) |
| `wxe_util` | `lib/wx/c_src` | -- | OUT (wx GUI; headless OTP `undef`s too) |

Plus the always-resident core NIFs that DREAM serves as native BIFs / interp
dispatch (`erlang`, `erts_internal`, `ets`, `binary`, `re`, `unicode`, `os`,
`math`, `atomics`, `counters`, `persistent_term`, `erts_debug`, `net_kernel`):
**COVERED** -- the gap sweep reports 0 residual across them.

## Ranked gaps (real-OTP-29-succeeds; ordered by real-world impact)

### 1. `socket` / `net` direct API -- MISSING (HIGH impact)

Pinned OTP 29 **succeeds** (verified): `socket:open(inet, stream, tcp)` -> `{ok, S}`;
`net:getaddrinfo("localhost")` -> `{ok, [...]}`. esock is default-on in OTP 29.
DREAM loads the real `socket.beam`/`prim_socket.beam`, whose `nif_*` bodies hit
`nif_error(notsup)` -- degrading like an esock-*disabled* build. So any code
using the modern `socket`/`net` API directly gets `notsup` where OTP returns a
socket. **In-scope surprise.**

- Covered adjacent: `gen_tcp`/`gen_udp` with `{inet_backend, socket}` work via
  the shadowing BIFs in `dreamvm-bif-erlang` + `dreamvm-bif-inet`; the classic
  `inet` backend is fully covered. The gap is the *direct* `socket:*`/`net:*`
  surface (`socket:open/bind/listen/accept/send/recv/setopt`, `net:getaddrinfo`,
  `net:if_names`, ...).
- Named missing fns: `socket:open/1,2,3`, `socket:bind/2`, `socket:listen/1,2`,
  `socket:accept/1,2`, `socket:connect/2,3`, `socket:send/2,3,4`,
  `socket:recv/1,2,3,4`, `socket:setopt/3`, `socket:getopt/2,3`,
  `socket:sockname/1`, `socket:peername/1`, `socket:close/1`, `socket:info/0,1`;
  `net:getaddrinfo/1,2`, `net:getnameinfo/1,2`, `net:gethostname/0`,
  `net:if_names/0`, `net:if_name2index/1`, `net:if_index2name/1`.
- Fix: a real `socket_nif`/`prim_net` host over tokio/`std::net` +
  `getaddrinfo` (backlog `[Network/TLS] socket/prim_socket/net NIF host`;
  test seam `dream_socket_module_diff.rs`). Genuine-async recv/send/accept must
  `BifReturn::Trap` (never `block_on` -- ADR 0012).
- Sizing (from the design-phase estimate, 2026-07-10 lift): ~40 NIF fns
  behind the surface, a ~152-pair option matrix (`setopt`/`getopt` level
  x option), ~110 handlers total. Three hard problems to design before
  coding: (1) the SELECT-TOKEN contract -- esock's two-phase
  select/retry protocol (`{select, SelectInfo}` -> retry-on-ready) is
  structurally UNLIKE the trap machinery and needs its own
  completion-routing shape; (2) the owner-down hook (socket cleanup on
  owner exit -- the `Resource` OnOwnerDown machinery is the obvious
  home); (3) options breadth (the 152-pair matrix wants a
  table-generated handler skeleton, not 152 hand-written arms).

### 2. `crypto` exotic-curve + PQC + PKI re-encode -- PARTIAL (MEDIUM impact)

The mainline OpenSSL-backed crypto surface is COVERED (hashes, HMAC, AES/ChaCha
AEAD, RSA, ECDSA P-256/384/521, Ed25519, ECDH incl. secp256k1 via `k256`,
`public_key` sign/verify/PEM/DER for RSA+EC). Pinned OTP 29 succeeds at, and
DREAM honest-`notsup`s, the following -- each an in-scope surprise:

- **Exotic ECDSA/ECDH curves:** Koblitz/brainpool/binary families
  (`brainpoolP256r1`/`...384r1`/`...512r1`, `sect*`, `c2*`). `secp256k1` is
  COVERED (`k256`); `unwired_ecdsa_curve_error` classifies the rest.
- **PQC:** `ML-DSA`/`ML-KEM`/`SLH-DSA` sign/verify/keygen (need PQC backends).
- **Signature edge algs:** DSS, `ed448`, `Ed25519ph` (prehash), RSASSA-PSS with
  an MGF1 digest distinct from the signing digest (`rsa` crate ties MGF1 to the
  signing digest), true RFC-8017 max-salt (`-2`) verify.
- **`public_key` PKI re-encode:** `'Certificate'`/`'OTPCertificate'`
  `der_encode`/`pem_encode`/`sign` land byte-exact for RSA/EC/SPKI; a *decode ->
  re-encode* round-trip raises `notsup` (lossy validity/extension decode).
  PKCS#8 legacy PBES1/DES-EDE3/AES-192; PKCS#12 (`.p12`/`.pfx`) bundle load;
  SPKI deep-decode of DSA/ML-DSA/ML-KEM/SLH-DSA.

Full per-fn breakdown + OTP-source citations: `docs/crates/dreamvm-bif-crypto.md`
and the `## v0.7 Crypto / PKI completeness` block in `backlog.md`.

### 3. `re` PCRE2 residue -- PARTIAL (LOW impact; engineering-decision flag)

Engine is `fancy-regex`. Pinned OTP 29 (real PCRE2) succeeds at, and DREAM
`notsup`s: PCRE2 recursion / DEFINE subroutines, `\R`/`\X`, possessive-quantifier
edge cases, `{newline, cr|any}` (and the `crlf` strictness residual), and
PCRE2-only compile options accepted-and-discarded (`dupnames`, `dollar_endonly`,
`bsr_*`, `ucp`). None are exercised by OTP stdlib / Elixir / Phoenix. Closing it
needs a libpcre2 C-FFI ADR (ADR 0009). Detail: `docs/crates/dreamvm-bif-erlang.md`.

## Non-gaps worth recording (parity, not surprises)

- `dyntrace`, `erl_lint`/`v3_core` NIF accel: pinned OTP falls back to pure
  Erlang (or no-ops) when the `.so` is absent -- SUCCESS via fallback; DREAM's
  pure path matches. Not a gap.
- `wxe_util:queue_cmd/16`: wx GUI; `error:undef` on headless OTP 29 too. OUT.
- The `jiffy` NIF is a third-party package, not OTP-shipped; DREAM ships
  `jiffy:encode/1`+`decode/1` and the arity-2 option matrix is tracked in
  `backlog.md` (`[jiffy]`) -- relevant to real-world NIF-package coverage but
  not part of the OTP-29 base NIF surface.

## Doc-accuracy note (surfaced during this audit)

`coverage-status.md` lists `zstd` among "NIF-absent surfaces stay
honest-`notsup`". That is stale: `dreamvm-bif-zstd` ships the native `zstd:*`
surface (covered + fixture-tested, `zstd_probe.beam`). Corrected in the table
above; the `coverage-status.md` line should be groomed on its next edit.

## Bottom line

MFA-presence is at parity (sweep: 1 out-of-domain residual). The BACKEND gaps
that break real OTP-29-succeeding code, ranked: **(1) the `socket`/`net` esock
direct API (MISSING, high impact)**, **(2) crypto exotic-curve / PQC / PKI
re-encode (PARTIAL, medium)**, **(3) `re` PCRE2 residue (PARTIAL, low)**. Every
other genuine NIF host is COVERED or covered-by-parity.
