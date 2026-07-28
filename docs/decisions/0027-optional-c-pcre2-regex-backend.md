# ADR 0027 -- Optional C (libpcre2) regex backend for the PCRE2-exotic `re` tail

Status: accepted (2026-07-06)

Trigger: the v0.7 NO-SURPRISES bar (anything a standard OTP 29 build does,
DREAM does too). ADR 0026 set the curated-C-backend posture and named the
`re` PCRE2-exotic residue as the second candidate under it; this ADR governs
that residue. Relates to ADR 0026 (the posture template and first curated
backend), ADR 0009 (perf-unsafe feature gate, does not apply), ADR 0021
(necessary-FFI carve-out), ADR 0008 (differential oracle), ADR 0025 (the
NIF boundary is Rust-native; general C `erl_nif` binary-compat stays out).
Does not weaken any of them.

## Context

The v0.7 bar is NO SURPRISES versus the `mise.toml`-pinned OTP 29.0.1:
anything a standard OTP 29 build does, DREAM does too. `dreamvm-bif-erlang`'s
`re` module reaches that bar for the whole mainline surface with the
pure-Rust `fancy-regex` crate: lookahead/lookbehind, backreferences, named
groups, conditionals, atomic groups, possessive quantifiers, `\K`, `\R`
(any-newline), POSIX classes (`[[:alpha:]]`), `\p{...}` unicode properties,
inline flags (`(?i)`/`(?i:...)`), comments (`(?#...)`), `\Q...\E` quoting,
and the default `$`/`\Z` end-anchor semantics. All of it is oracle-verified
byte-identical to OTP 29.0.1 (`tests/oracles/re_oracle.toml`,
`tests/re_differential_sweep.rs`).

What remains is a small tail that OTP 29 (built on PCRE2 10.47,
`erts/emulator/pcre/pcre2.h`: MAJOR 10, MINOR 47) supports but `fancy-regex`
cannot express faithfully:

- **`{newline, cr}` / `{newline, any}`** and strict **`{newline, crlf}`** --
  `fancy-regex` has only the `\n`-only and the `{cr,lf}` line-terminator
  models. OTP's `re.erl` (lines 230-246) defines six NLSpec conventions
  (`cr`, `lf`, `nul`, `crlf`, `anycrlf`, `any`); `erl_bif_re.c:189-191`
  wires all six to the native `PCRE2_NEWLINE_*` constants. A faithful
  pure-Rust fix would need a flag-aware `.`/`^`/`$` rewrite whose silent-
  divergence risk (inline `(?m)`/`(?s)` toggles, `.` at CRLF-pair boundaries)
  outweighs the value for conventions no BEAM consumer exercises.
- **`\X` (extended grapheme cluster)** -- needs full UAX #29 segmentation;
  no pure-Rust regex engine expresses it as a match construct, and a
  base+marks approximation would silently diverge on emoji/RI/Hangul.
- **PCRE2 recursion `(?R)`/`(?0)`** and **subroutine / `(?(DEFINE)...)`
  calls** (`(?1)`, `(?&name)`, ...) -- `fancy-regex` parses `(?R)` but does
  not recurse (it would return a wrong span, a silent wrong answer);
  subroutines fail to compile in `fancy-regex` already. DREAM rejects
  `(?R)` explicitly on the default path to avoid the silent-wrong-span
  path.
- **`dupnames`** (duplicate named groups) -- `fancy-regex` stores named
  groups in a map and silently shadows duplicates; OTP's `re.erl:69,220,1940`
  maps `dupnames` to PCRE2_DUPNAMES.
- **Possessive-quantifier edge cases** -- `fancy-regex` supports possessive
  quantifiers in general (the oracle verifies the common forms); the residue
  is the edge cases where its backtracking VM diverges from PCRE2. These
  surface as `fancy-regex` parse/reject failures and ride the same fall-
  through path as `\X` and the recursion constructs.

Before this ADR every one of these returned an honest `notsup` / `{error, _}`
(loud, never a silent wrong answer). That is defensible parity-by-absence
only when the reference also cannot do it. OTP 29 CAN. So the tail is a
real, if narrow, surprise gap. None of it is exercised by standard OTP /
Elixir / Phoenix code, but "no surprises" is the bar.

Two ways to close it: reimplement the constructs in pure Rust (unbounded;
UAX #29 grapheme segmentation plus a faithful backtracking recursion VM is a
second regex engine), or bind the same C library OTP itself uses (libpcre2).
The latter is available now and is byte-for-byte the reference implementation:
OTP's `re` IS libpcre2 (`erl_bif_re.c:40` includes `../pcre/pcre2.h`), so a
pattern routed to libpcre2 is matched by the very same engine.

## Decision

Adopt the same pure-Rust OR +C posture as ADR 0026, expressed as a
per-crate, default-OFF Cargo feature.

1. **The default build stays pure-Rust and single-binary.** `cargo build`
   pulls no libpcre2, links no C regex, and needs no C toolchain beyond what
   `fancy-regex`/`regex` already require. The default surface is exactly
   what shipped before: the exotic tail returns an honest `notsup` /
   `{error, _}`. Nothing about the default posture changes.

2. **Enabling the `c-pcre2` feature ADDS capability, never changes existing
   answers.** `cargo build -p dreamvm-bif-erlang --features c-pcre2` pulls
   the `pcre2` crate (which builds the bundled PCRE2 10.x C source via
   `pcre2-sys` + `cc`) and routes the C-only tail to it. Every pattern the
   pure-Rust path already answers is untouched; the C backend is consulted
   only at the sites that would otherwise return `notsup` or fail to
   compile. The feature is purely additive.

3. **Pure-Rust-first is a hard rule, not a preference.** A construct goes to
   the C backend only if no mature pure-Rust crate covers it faithfully.
   `\R`, the default `$`/`\Z` end-anchor, `bsr_anycrlf`/`bsr_unicode`, and
   `dollar_endonly` all moved to (or stayed in) the pure-Rust path because
   `fancy-regex` handles them; they are NOT in the C tail. When a faithful
   pure-Rust implementation of a tail construct lands, it moves to the
   default build and leaves `c-pcre2`.

4. **The C backend is a curated, closed set** -- the constructs enumerated
   above, wired to the SAME `re:compile`/`run`/`replace`/`split`/`inspect`
   BIF surface. It is not a general FFI escape hatch and not a path to
   loading arbitrary `.so` files (ADR 0025 keeps general `erl_nif`
   binary-compat out).

5. **Differential discipline is unchanged (ADR 0008).** Each newly-closed
   construct is cross-verified against real OTP 29.0.1 vectors. Because OTP
   and the `c-pcre2` build call the same PCRE2, the matched spans match
   byte-for-byte (PCRE2 is a deterministic backtracking engine given the
   same compile/match options).

6. **`re:version/0` tells the truth per build.** The default build
   advertises `fancy-regex`; the `c-pcre2` build advertises the libpcre2
   version it linked. Advertising is never wider than capability.

## Relationship to ADR 0026, ADR 0009, and ADR 0021

ADR 0026 (the OpenSSL crypto backend) set the posture this ADR follows and
named the `re` PCRE2-exotic residue as the second candidate under it. This
ADR is the direct application: default-off, pure-Rust-first, additive-only,
honest advertising. The framing is reused verbatim where it applies.

ADR 0009 governs `unsafe` reached for a PERFORMANCE win: default-off feature
gate plus >=20% criterion evidence. This is not that. There is nothing to
benchmark; the C backend is the only faithful implementation of these
constructs, not a faster one. The ADR-0009 benchmark bar does not apply,
exactly as ADR 0021 carved out for necessary FFI and ADR 0026 reaffirmed for
its crypto tail.

ADR 0021 named necessary-FFI unsafe as a category distinct from perf-unsafe.
The `c-pcre2` backend is the same category at the level of a whole
dependency: libpcre2 is the only extant implementation of these constructs
that clears the maturity bar. As with ADR 0026's OpenSSL:

- **DREAM writes no `unsafe` itself.** The `pcre2` crate is a safe,
  widely-used wrapper; its `unsafe` is internal and audited upstream.
  `dreamvm-bif-erlang` keeps `unsafe_code = "deny"`; no
  `#[allow(unsafe_code)]` module is needed for the regex path. The ADR-0021
  pattern (isolate `unsafe` to one audited module) is satisfied vacuously:
  the FFI unsafety lives entirely behind the crate boundary.
- **It IS default-off**, unlike ADR-0021's raw-sockopt path which had to be
  always-on to preserve drop-in parity. The C regex backend adds a C
  dependency and a build-time toolchain cost, so the cost/benefit inverts:
  the default must stay pure-Rust/single-binary, and operators who need the
  exotic tail opt in with full knowledge of the cost.

The code that calls `pcre2` cites this ADR and ADR 0021 at the module
boundary (`src/re_pcre2.rs`).

## The cost (stated plainly)

Enabling `c-pcre2` is not free, and the ADR does not pretend otherwise:

- **Build requirement.** Either system libpcre2 development headers, or (the
  default `pcre2-sys` path) the vendored PCRE2 10.x C source built by `cc`
  at compile time. The produced binary links libpcre2. The default single-
  binary, zero-C-toolchain build story is lost for that build. This is
  lighter than ADR 0026's OpenSSL: PCRE2 is a far smaller and more focused
  C library, and `pcre2-sys` vendors the source so no system lib is
  required.
- **Supply-chain surface.** PCRE2 is a mature C library with its own CVE
  history. A `c-pcre2` build inherits libpcre2's memory-safety risk for the
  regex path. This is the strongest argument for keeping it OFF by default.
- **Maintenance.** The `pcre2`/`pcre2-sys` crates and the underlying
  library must be tracked for security updates; the differential vectors
  must be regenerated on an OTP/PCRE2 bump like every other oracle.
- **Version coupling.** OTP 29.0.1 bundles PCRE2 10.47. The `pcre2-sys`
  build picks up whatever PCRE2 its bundled source provides (a recent 10.x).
  PCRE2 point releases are highly compatible at the pattern-semantics level,
  so a minor version skew is not a parity hazard for the constructs in
  scope, but the differential oracle is the authority either way.

The upside is bounded and concrete: absolute OTP-29 parity for a documented,
closed set of exotic regex constructs, on demand, without reimplementing a
backtracking recursion VM and a UAX #29 grapheme segmenter in pure Rust.

## Implementation plan (the concrete shape)

- **Feature flag:** `c-pcre2 = ["dep:pcre2"]` in
  `crates/dreamvm-bif-erlang/Cargo.toml`, default OFF. `pcre2 = { version =
  "0.2", optional = true }` pulls the safe high-level crate; `pcre2-sys`
  builds the bundled C source via `cc`.
- **FFI shim:** `crates/dreamvm-bif-erlang/src/re_pcre2.rs`, compiled only
  under the feature (`#[cfg(feature = "c-pcre2")] #[path = "re_pcre2.rs"]
  mod re_pcre2;` in `src/re.rs`). It uses `pcre2::bytes::{Regex,
  RegexBuilder}` (the safe API) on the RAW flattened subject bytes, so
  reported offsets are already byte offsets into the original binary (OTP
  `index` semantics) with no latin1 remap or UTF-8 offset translation. No
  `unsafe` enters this crate; the module holds no `#[allow(unsafe_code)]`.
- **Routing seam:** `compile_engine` in `src/re.rs`. Two-stage hybrid. (a)
  If `flags_need_pcre2` (`{newline, cr|any}`, strict `{newline, crlf}`,
  `dupnames`) route to PCRE2 before trying `fancy-regex`, because
  `fancy-regex` accepts these flags but cannot honor them faithfully.
  (b) Otherwise try `fancy-regex`; on parse/reject failure fall through to
  PCRE2, covering `\X`, `(?R)`/`(?0)`, subroutine/`DEFINE` calls, and the
  possessive-quantifier edge cases. The `Engine` enum gains a
  `Pcre2(Pcre2Program)` variant; `run`/`replace`/`split`/`inspect` dispatch
  on it.
- **Hybrid, not route-everything.** Everything `fancy-regex` accepts (the
  whole oracle-verified surface) keeps the pure-Rust path even with the
  feature on. Routing the proven common path through a second engine would
  buy no fidelity and add risk on the pre-compiled-MP hot path; the hybrid
  confines the new C code to the tail.
- **Differential test:** `tests/re_c_pcre2_differential.rs`, compiled only
  with `--features c-pcre2` (`#![cfg(feature = "c-pcre2")]`). Cross-verifies
  `{newline, cr|any}`, strict `crlf`, `\X`, `(?R)`/`(?0)`, subroutine +
  `(?(DEFINE)...)`, and `dupnames` against OTP 29.0.1 byte-for-byte. Also
  guards the routing: patterns `fancy-regex` accepts stay on the fancy path
  even with the feature on (no accidental capture by the PCRE2 tail).
- **CI:** the default gate (`just preflight`) covers the pure-Rust path and
  is byte-identical to before. The feature build is validated separately
  (build + clippy + the `c-pcre2` differential suite) so the C path cannot
  rot silently.

## Consequences

- `dreamvm-bif-erlang` gains an optional `pcre2` dependency behind the
  `c-pcre2` feature. Default builds and the CI default gate are
  byte-identical to before.
- Newly reachable under `c-pcre2`: `{newline, cr}`, `{newline, any}`,
  strict `{newline, crlf}`, `\X`, `(?R)`/`(?0)`, subroutine calls
  (`(?1)`/`(?&name)`/...), `(?(DEFINE)...)`, `dupnames`, and the
  possessive-quantifier edge cases. All byte-match OTP 29.0.1.
- **Bounded residuals on the PCRE2 tail:** `firstline` and `dollar_endonly`
  combined with a C-only construct raise an honest `Unsupported` (the
  `pcre2` crate's builder exposes neither compile option, and PCRE2 has no
  in-pattern verb for them; a pattern reaches the PCRE2 tail with them only
  in the rare combination of a C-only construct plus one of these options,
  so an inline `run` raises `badarg`, never a plausible wrong `nomatch`).
  `anchored` +
  `global` keeps the same re-anchor-per-continuation gap as the pure-Rust
  path.
- The crate scope doc's `re:` engine-decision section and the
  `[Stdlib] re:` backlog entries now cite this ADR as the governing
  decision, correcting the earlier "ADR 0009" placeholder (0009 is the
  perf-unsafe ADR and does not govern this path).
- Pre-1.0, the feature name and the exact construct set may still change;
  the posture (default-off, pure-Rust-first, additive-only, honest
  advertising) is the stable part.

## Out of scope

- **Anything beyond the constructs enumerated above** plus the newline
  flag. Other `re` gaps (the MP shape being a resource, not OTP's
  `{re_pattern, _, _, _, BinaryBlob}` tuple; the `anchored`+`global`
  re-anchor edge) are independent and unchanged by this ADR.
- **The v0.8 Rust<->BEAM interop boundary.** This is a feature-gate
  decision, orthogonal to the native-call ergonomic layer. The `Engine`
  enum is crate-internal; the `re:compile`/`run`/`replace`/`split`/`inspect`
  BIF signatures are identical on both paths, so nothing here constrains
  v0.8's freedom to reshape term representation or the BIF fast-entry
  codegen. No conflict with the v0.8 work.
- **A general C `erl_nif` binary-compat path.** ADR 0025 keeps that out;
  `c-pcre2` is a curated, closed dependency, not an escape hatch.
- **Hardening libpcre2 against malicious patterns from untrusted bytecode.**
  DREAM is single-tenant; the trust model has VM-internal regex running on
  patterns the operator's own code supplied. PCRE2's own recursion guard
  and match-depth limits (set the same way OTP's `erl_bif_re.c` sets them)
  bound catastrophic backtracking the same way C BEAM bounds it.
