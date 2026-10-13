# ADR 0021: Necessary-FFI unsafe carve-out (distinct from ADR-0009 perf-unsafe)

Status: accepted (2026-06-22)

Relates to ADR 0009 (safe-Rust default; perf-unsafe behind a feature gate +
benchmark). Does NOT supersede or weaken it.

## Context

The workspace defaults to `unsafe_code = "forbid"`. ADR 0009 governs `unsafe`:
safe Rust is the default, and `unsafe` reached for a PERFORMANCE win is allowed
only behind a per-crate Cargo feature gate (default off) with measured evidence
on a realistic workload that the gain pays for the unsafe code.

That rule is framed entirely around *perf* unsafe. It does not fit a second,
genuinely different case that BEAM parity forces: **necessary FFI**, a syscall
or C-ABI call that has no safe wrapper in `std` / `socket2` / `rustix` and is the
ONLY way to implement an observable OTP behaviour. Two reasons the ADR-0009 test
mis-applies here:

1. It is not a speed optimization. It is the only implementation. There is
   nothing to benchmark; a measured-gain requirement is meaningless.
2. A feature-gate-default-off would mean the feature does not work unless an
   operator flips a build flag, which defeats the drop-in BEAM-parity goal (OTP
   supports it out of the box).

The trigger was `inet:setopts({raw, Protocol, OptNum, ValueBin})` (and the
matching `getopts`): OTP passes an arbitrary raw option straight to
`setsockopt(2)`. `socket2`/`rustix`/`std::net` expose only *typed* options, so
the raw pass-through requires a direct `libc::setsockopt`/`getsockopt` call,
which is `unsafe` FFI. Without it DREAM returns `badarg` where OTP returns `ok`:
an observable parity gap.

## Decision

Name **necessary-FFI unsafe** as a category distinct from ADR-0009 perf-unsafe,
permitted under a tight discipline. It is allowed when ALL of:

1. **Genuinely necessary.** No safe wrapper exists in `std` / `socket2` /
   `rustix` / an existing safe dependency for the exact operation. The ADR or
   the module doc names what was checked and why each was insufficient.
2. **Module-isolated.** The crate keeps `unsafe_code = "deny"` (overriding the
   workspace `forbid`) and opens it with a single narrow `#[allow(unsafe_code)]`
   on exactly ONE small, audited module. No `unsafe` leaks beyond that module.
3. **Audited safety argument written at the call site.** The invariant that
   makes the call sound is documented. (For the trigger: the kernel validates
   the option payload, so a wrong optname/length is a clean `{error, einval}`,
   not memory-unsafe.)
4. **Not a perf optimization.** If the motivation is speed, ADR 0009 applies
   instead (feature gate + measured gain). This carve-out is ONLY for
   "no safe way to express the syscall/C-ABI call at all."

ADR 0009 is unchanged: perf-unsafe still requires the feature gate + benchmark.
This adds a second, narrower lane beside it; it does not widen the perf lane.

## Consequences

- `dreamvm-bif-inet` carries the first necessary-FFI unsafe: `raw_sockopt.rs`
  (the `libc::setsockopt`/`getsockopt` pass-through for `{raw,...}` options),
  under `unsafe_code = "deny"` + one `#[allow(unsafe_code)]` module. The
  `{raw, P, O, ValBin}` setopts/getopts path now matches OTP (`ok` /
  `{raw,P,O,<<Bytes>>}` read-back) instead of `badarg`.
- Future necessary-FFI requests are judged against the four conditions above,
  not against ADR 0009's measurement requirement. Each still gets a one-line note in the
  crate scope doc (the module + why no safe wrapper exists).
- The pattern to copy: `unsafe_code = "deny"` at the crate, a single audited
  module with `#![allow(unsafe_code)]` and the safety argument, no `unsafe`
  elsewhere. (`dreamvm-gc`'s arena is the prior module-isolation template,
  though that one is feature-gated perf-unsafe under ADR 0009: a different
  category.)
