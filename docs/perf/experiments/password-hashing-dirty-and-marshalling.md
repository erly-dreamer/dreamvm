# Password hashing dirty work and marshalling

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). REFRAMED: this is first a
FAIRNESS bug by DREAM's own standard (resilience.md forbids blocking the
scheduler thread for sync syscalls; a 100-300ms synchronous bcrypt/argon2 hash
freezes every co-scheduled process the same way), and only second a perf item.
Two separable pieces: (1) S -- verify + fix the likely argon2 double-compute
(raw hash + PHC string computed independently; build the PHC string from the
already-computed raw output, byte-identical to :argon2_elixir); (2) M-L --
dirty-CPU routing, which DEPENDS on a dirty-CPU substrate that does not exist
yet ([[dirty-work-and-long-bifs]] on the zeek branch) -- scope the substrate as
its own arc first. Ignore the doc's borrowed-input marshalling lead: the KDF
CPU dominates by 3-4 orders of magnitude; the win is WHEN the work runs.

## Status

Research candidate. This is a focused follow-up to
[[experiments/dirty-work-and-long-bifs]] for bcrypt, scrypt, and argon2
password work. It is also distinct from [[experiments/crypto-asn1-pipeline]]:
the security-sensitive crypto primitive stays in battle-tested crates, while
the VM opportunity is scheduling, marshalling, and avoiding duplicate work.

## Current shape

The plain Rust password APIs run synchronously and return owned strings:

- bcrypt hashes through `bcrypt::hash`
  (`crates/dreamvm-bif-password/src/bcrypt.rs:43`)
- bcrypt verifies through `bcrypt::verify`
  (`crates/dreamvm-bif-password/src/bcrypt.rs:62`)
- scrypt hashes through `Scrypt.hash_password_customized`
  (`crates/dreamvm-bif-password/src/scrypt.rs:64`)
- argon2id hashes through `Argon2::hash_password`
  (`crates/dreamvm-bif-password/src/argon2id.rs:72`)
- argon2id verifies by parsing a PHC string and calling `verify_password`
  (`crates/dreamvm-bif-password/src/argon2id.rs:102`)

The NIF-compatibility module documents the upstream community precedent:
`:bcrypt_elixir` marks `hash_nif/2` and `checkpass_nif/2` as
`ERL_NIF_DIRTY_JOB_CPU_BOUND`
(`crates/dreamvm-bif-password/src/nif.rs:20`). `:argon2_elixir` marks
`hash_nif/10` and `verify_nif/3` the same way
(`crates/dreamvm-bif-password/src/nif.rs:43`). DREAM currently exposes these
through ordinary BIF wrappers with fixed costs, for example bcrypt at cost 100
and argon2 hash at cost 300
(`crates/dreamvm-bif-password/src/nif.rs:225`,
`crates/dreamvm-bif-password/src/nif.rs:299`).

The term boundary copies input eagerly:

- `binary_bytes` copies every binary with `to_vec`
  (`crates/dreamvm-bif-password/src/nif.rs:112`)
- `charlist_bytes` builds a new `Vec<u8>` and advances through cloned tails
  (`crates/dreamvm-bif-password/src/nif.rs:123`)
- `charlist_of` builds output strings as cons lists, one byte at a time
  (`crates/dreamvm-bif-password/src/nif.rs:145`)

The argon2 NIF hash path computes raw output with `hash_password_into`, then
computes a PHC-encoded string with `hash_password`
(`crates/dreamvm-bif-password/src/nif.rs:335`,
`crates/dreamvm-bif-password/src/nif.rs:355`). Confirm this with a benchmark
before changing it, but the shape suggests the encoded case may pay the argon2
work twice. Raw output hex also uses `format!` per byte
(`crates/dreamvm-bif-password/src/nif.rs:459`).

## Candidate experiments

### Password-work attribution

Add counters for:

- bcrypt hash and verify calls by cost
- argon2 hash and verify calls by memory, time, parallelism, and hash length
- scrypt hash and verify calls by ln, r, p, and output length
- wall time spent inside each password primitive
- scheduler reductions consumed before the call returns
- bytes copied from binary and charlist inputs
- bytes emitted as charlist or binary outputs
- argon2 calls that request raw, encoded, or both outputs

Expected upside: high for prioritization. These calls are intentionally slow,
so wall-clock outliers need to be visible before they are routed to dirty work.

Risk: low if counters are disabled by default and avoid logging secret data.

### Dirty CPU route for password calls

Route expensive password calls through the dirty CPU substrate from
[[experiments/dirty-work-and-long-bifs]]:

- bcrypt hash and checkpass
- argon2 hash and verify
- scrypt hash and verify
- primitive APIs when called from DreamVM BIFs or NIF shims

The result should be delivered back to the calling process without blocking the
scheduler slot. The upstream dirty-NIF precedent is especially strong here
because bcrypt, argon2, and scrypt are designed to burn CPU or memory by
construction.

Expected upside: high for latency fairness. Throughput may not increase, but
unrelated processes should stop waiting behind password work.

Risk: medium. Result delivery, process death while work is running, and dirty
pool sizing need a simple common policy.

### Single-compute argon2 output

Investigate whether the NIF hash path can compute argon2 once when both raw and
encoded outputs are requested:

- keep `hash_password_into` as the authoritative raw output
- build the PHC string from algorithm, version, params, salt, and raw output
- use the same PHC base64 alphabet and padding behavior as RustCrypto
- byte-compare against `:argon2_elixir` and the current implementation
- fall back to the current two-call shape if the crate cannot expose a stable
  single-compute encoding path

Expected upside: high for `hash_nif/10` if double compute is real. This could
halve the expensive part of an argon2 hash path that needs both values.

Risk: medium. PHC formatting must remain byte-for-byte compatible with the
Elixir wrapper and existing tests.

### Borrowed input marshalling

Avoid copying inputs where the called primitive can consume a borrowed view:

- borrow whole-byte binary input for password and salt arguments
- keep charlist conversion for NIF compatibility, but pre-size the output vector
  when the list length is cheap to know
- use a borrowed proper-list iterator if the term API grows one
- use stack or small-vector storage for fixed-size salts and short stored hashes
- avoid converting stored hashes through `String` unless UTF-8 validation is
  needed by the downstream crate

Expected upside: low to medium for bcrypt, higher for large stored strings or
large argon2 inputs. The CPU work dominates, but reducing boundary overhead
helps small test costs and fairness counters.

Risk: low to medium. The borrowed path must not outlive term storage or expose
mutable data to password crates.

### Output builders

Specialize the small string builders:

- replace per-byte `format!` hex with a table encoder or `faster-hex`
- reserve exact output sizes for charlists
- build binaries directly for primitive APIs that do not need NIF charlists
- keep NIF-compatible charlist output where Elixir wrappers expect it
- avoid temporary `String` where a byte vector is sufficient

Expected upside: low for real-cost bcrypt and argon2, medium for low-cost tests
and hot verification loops.

Risk: low. Compatibility tests should catch output-shape drift.

## Fastest maintainable track

Start with:

- counters for call count, cost parameters, wall time, and copy bytes
- dirty CPU routing for bcrypt, argon2, and scrypt calls
- fast hex encoding
- exact-size output reservations
- a benchmark proving whether argon2 encoded output double-computes

This stays in safe Rust and keeps the crypto primitive implementations inside
the existing battle-tested crates.

## Fastest-period track

If password work is visible after dirty routing:

- single-compute argon2 PHC construction if the encoding can be proven stable
- dedicated dirty CPU pool sizing for memory-hard password work
- optional feature-gated provider swap if a maintained crate exposes faster
  argon2 or bcrypt on the target platform
- borrowed binary input APIs in the term layer
- direct binary return paths for non-NIF primitive APIs

No unsafe code is required for the first pass. A perf-max variant should only
enter native provider or SIMD territory behind a feature gate with stable test
vectors and side-channel review.

## Attribution plan

Bench:

- bcrypt hash and verify at cost 4, 12, and high configured costs
- argon2 hash and verify at Phoenix-auth defaults and high memory settings
- scrypt hash and verify at current defaults
- Phoenix `phx.gen.auth` style registration and login loops
- a ping-pong process competing with password work on the same scheduler
- malformed-hash verify paths, because they should remain cheap

Success criteria:

- unrelated process latency improves while password work is running
- dirty pool queueing is visible and bounded
- argon2 hash path avoids duplicate KDF work if the single-compute path lands
- no change to PHC strings, bcrypt variants, or `:argon2_elixir` tuple shapes
- no secret bytes appear in counters or logs

## Notes

This is security-sensitive code. Prefer provider crates with known test vectors
over local crypto changes. The VM optimization target is mostly around when and
how the work runs, not the password algorithms themselves.
