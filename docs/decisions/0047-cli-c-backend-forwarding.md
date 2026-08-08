# ADR 0047: Forward the curated C backends from the CLI, without a "full parity" claim

Status: accepted (2026-08-08)

Relates to ADR 0026 (optional C OpenSSL crypto backend), ADR 0027 (optional C
PCRE2 regex backend), ADR 0025 (the native boundary stays Rust-native), and
ADR 0008 (differential oracle). Weakens none of them.

## Context

ADRs 0026 and 0027 each added a curated, default-off C backend that closes an
exotic tail no mature pure-Rust crate reaches: OpenSSL for Ed448, brainpool and
binary EC curves, DSS, SRP, and RSA X9.31; PCRE2 for `\X` graphemes, `(?R)` and
subroutine calls, `(?(DEFINE))`, duplicate names, and the CR / `\R` newline
modes. Both are purely additive, both are maintained, and both pass their
differential suites.

Neither is reachable from the shipped executable. The features exist only on
their leaf crates, `dreamvm-bif-crypto` and `dreamvm-bif-erlang`; nothing in
`dreamvm-cli` or `dreamvm` forwards them. A user of the CLI therefore cannot
enable a capability the project already implements and tests, and
[known limitations](../reference/known-limitations.md) has been admitting
exactly that for the regex half.

So the C-only tails are genuine out-of-box gaps, even though "we support this
under a feature build" is true. That gap is packaging, not implementation.

## Decision

**Forward the existing leaf features to the CLI as default-off features, and do
not name the result "full parity".**

1. **The default build is unchanged.** No C crypto, no libpcre2, no C toolchain
   requirement, single binary. Everything ADRs 0026 and 0027 fixed about the
   default posture holds exactly as written; `--no-default-features` remains the
   leanest build.

2. **Three opt-in features, not one.** `c-openssl` and `c-pcre2` forward
   individually, and `c-backends` turns on both. A deployment that needs the
   exotic curve tail should not be forced to also build PCRE2 from source, and
   the two have unrelated prerequisites.

3. **The aggregate feature is named for its mechanism, not for an outcome.**
   `c-backends` says what it does. A `full-parity` name would be false: enabling
   both leaves SLH-DSA deferred on backend maturity, wx absent, and the other
   DEFERRED and OUT-OF-DOMAIN rows in the
   [parity register](../reference/otp-parity-gaps.md) untouched. A feature flag
   that overclaims is worse than no flag, because a user who enables it stops
   looking.

4. **Capability advertising continues to tell the truth per build.** ADR 0026
   clause 6 and ADR 0027 clause 6 already require `crypto:supports/*` and
   `re:version/0` to reflect the compiled backends and never to advertise wider
   than capability. Forwarding changes nothing there — it only makes the wider
   build reachable.

5. **Prerequisites are the user's, and are reported rather than assumed.**
   `c-openssl` needs OpenSSL 3.x headers and libraries plus a C toolchain;
   `c-pcre2` builds bundled PCRE2 source and needs a C compiler. `dreamvm
   doctor` reports which backends the running executable was built with, so a
   deployment can verify what it actually has rather than inferring it from a
   build command someone ran earlier.

6. **No static-packaging promise.** This ADR forwards features; it does not
   commit to shipping prebuilt binaries with C backends linked, and it does not
   change the embedder story. An embedder that wants the tail enables the same
   features on its own dependency edge.

## Consequences

A user who needs the exotic tail has a supported, documented route to it, and
the parity register can say that the tails are reachable-by-opt-in rather than
unreachable. The default remains what every ADR before this one specified.

The honest residue: enabling `c-backends` still does not make DREAM
OTP-parity-complete, and this ADR deliberately refuses to imply otherwise. The
register remains the authority on what is left.

Reversible pre-1.0. If the pure-Rust crates mature — which ADRs 0026 and 0027
both require the project to prefer — the tail algorithms move to the default
build and these features shrink toward empty, which is the intended end state.
