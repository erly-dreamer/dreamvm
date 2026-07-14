# OTP surface coverage

This page summarizes DREAM's coverage of the OTP 29.0.1 BIF, opcode, standard
library, and introspection surfaces. It is a maintainer snapshot, not a work
queue. Unfinished implementation belongs in [the backlog](backlog.md), and
user-visible constraints belong in [Known limitations](../known-limitations.md).

Re-run the sweeps when the pinned OTP version changes. The complete procedure
is in [the OTP bump guide](otp-bump-procedure.md).

## BIF surface

`cargo xtask bif-gap-sweep` reports no missing MFA where the pinned standard
OTP build succeeds. Its only inventory difference is
`wxe_util:queue_cmd/16`; the reference installation was built without wx and
also reports `undef` for that GUI binding.

The native surface includes the modern socket/net APIs, zstd streaming and
dictionary operations, jiffy encode/decode options, and the crypto algorithms
used by the pinned OTP and maintained acceptance fixtures. The compatibility
matrix and differential tests own the detailed behavior claims.

The default build uses safe Rust implementations. Optional, default-off
backends extend algorithms that do not have a suitable safe Rust
implementation:

- `dreamvm-bif-crypto/c-openssl` adds the supported OpenSSL-backed EC, Ed448,
  and DSA operations; and
- `dreamvm-bif-erlang/c-pcre2` adds PCRE2 behavior not implemented by the safe
  regex path.

SLH-DSA remains unsupported because the OpenSSL Rust binding exposes no safe
API for it. `erlang:system_info(info)` is a separate observability limitation,
not a missing BIF registration.

## Opcode surface

The interpreter accepts every opcode emitted by the OTP 29 compiler. The old
`set_tuple_element/3` instruction is not emitted by OTP 29 and remains
unsupported for older bytecode.

OTP's `executable_line` and `debug_line` markers load and execute. DREAM keeps
ordinary line information for stack traces, but it does not yet collect OTP's
native per-line coverage counters. The `code:get_coverage/2` family therefore
presents the no-coverage behavior implemented in the current stubs. That
runtime coverage substrate is tracked in the backlog.

OTP 29 native-record instructions load, interpret, JIT, hash, and encode
through ETF. Cross-module record access checks the exporting module's record
definition. The real fixture coverage lives in
`crates/dreamvm-interp/tests/native_records.rs`.

## Standard library surface

OTP modules that are implemented in Erlang run as ordinary bytecode. BIF-backed
exports are checked against DREAM's native and interpreter dispatch tables.
The inventory classifies an export as covered when DREAM implements it, runs
the OTP bytecode implementation, or returns the same result as the pinned OTP
build when an optional native backend is absent.

Behavior still needs a differential test. Presence in the inventory does not
prove error shape, ordering, timing, or side effects.

## Introspection

The maintained differentials cover `statistics/1`, `process_info/1,2`,
`system_info/1`, `system_flag/2`, `port_info/1,2`, scheduler wall time, CPU
topology, and scheduler binding. Values that describe VM internals may differ,
but their types and protocol shapes follow OTP.

The remaining explicit gap is `erlang:system_info(info)`. OTP builds its large
allocator report from the ERTS `alloc_util` carrier model. DREAM uses Rust's
allocator interfaces and cannot reproduce those figures faithfully, so it
returns `badarg` instead of fabricating a partial report. The backlog records
the instrumentation needed to change that behavior.

## Verification commands

```console
cargo xtask bif-gap-sweep
cargo xtask check-bif-duplicates
cargo xtask check-compat-matrix
cargo xtask check-fixture-provenance
```

`just gate` runs the inventory and provenance checks used for routine changes.
`just preflight` adds the full test and differential matrix. A green inventory
check means the declared surface is internally consistent; compatibility
claims still rely on the associated real `.beam` fixture or live OTP oracle.
