# NIF native-call ABI -- the "native code" half of v0.7

> **A CAPABILITY lever, not a latency-rig lever.** Unlike every other entry
> here, this moves no ratio toward parity -- it converts honest-`notsup`
> surfaces into real functionality. Measure by "real esock/crypto/zstd works +
> byte-matches OTP," not by a DREAM/C-BEAM ratio.

- **Lever**: a native-call ABI so DREAM runs code whose only OTP implementation
  is a NIF (esock/`prim_socket`, zstd, exotic-curve/PQC crypto, user NIFs), and
  the shared foundation for v0.8 Erlang<->Rust interop.
- **Branch**: `perf/nif-abi`
- **Status**: not-started. **The one v0.7 track that is a genuine fork in effort.**

## Current state

DREAM has **no NIF runtime**. `erlang:load_nif/2` is intercepted and returns a
BEAM-faithful `{error,{load,not_supported}}`
(`dreamvm-interp/src/dispatch/runtime_code_loading.rs:446-506`); two special
cases (`prim_tty`; `crypto`/`bcrypt_nif`/`argon2_nif`) return a fake `ok` so the
wrapping module's `-on_load` commits and DREAM's **native Rust BIF kernels**
answer at MFA dispatch instead of loading the C NIF. Honest-`notsup` surface
(`coverage-status.md:24-29`): `socket`/`prim_socket` (esock), `zstd`,
exotic-curve/PQC crypto. The seams to extend (NOT reinvent): `RustProcess`
(`dreamvm-rust-process.md` -- native-process boundary), `Resource<T>`
(`dreamvm-resources.md:18-21` -- the explicit `enif_make_resource` analog +
GC drop hook), the trap/resume model (ADR 0014:78-92 -- dirty-scheduler home).

## THE KEY DESIGN FORK (decide in NIF-0 ADR)

`ERL_NIF_TERM` **IS** a C BEAM `Eterm` machine word (`erl_nif.h:108`); the whole
API allocates on the C BEAM process heap and some functions
(`enif_is_identical`/`enif_compare`) bit-inspect the word with no env. **DREAM's
narrow tagged-`u64` `Term` shares none of that layout** (different tags, `i61`
vs OTP `i60`, Rust-heap pointers not process-heap offsets, atom/pid/port boxed
not immediate). So:

- **(A) Full binary-compatible `erl_nif`** (existing `.so` loads unmodified) =
  NOT "wire up dlopen" -- a **per-call `Eterm`-emulation arena + a shim at every
  `enif_make_*`/`enif_get_*`/`enif_inspect_*`/`enif_is_identical`/`enif_compare`
  boundary**, marshaling DREAM's narrow term to/from C-BEAM's. Large, unsafe,
  high fidelity burden; the single biggest cost driver; hostage to ADR-0013
  internals.
- **(B) DREAM-native Rust NIF interface** (rustler-shaped, speaks DREAM `Term`
  natively, no `.so` ABI compat). Cheapest, aligns with `RustProcess`/`Resource`,
  and IS what v0.8 interop wants ergonomically -- but loads zero existing NIFs;
  esock/zstd/curves must be re-authored in Rust (crypto/password largely already
  are).
- **(C) both/curated**: (B) as the spine + a narrow curated `erl_nif` shim for a
  *vetted* NIF set.

**Recommendation to characterize (not pre-decide)**: the roadmap's "build the
boundary ONCE with v0.8 as the known consumer" points hard at **(B) as the
spine**. The open fork is whether (A)'s binary-compat shim is in v0.7 scope at
all, or whether v0.7 ships (B) + re-authored native esock/zstd/crypto-curves
(closing the named `notsup` surfaces without `.so` loading) and defers/curates
full `erl_nif` binary-compat as its own ADR'd sub-program. The pure-Rust north
star (ADR 0011) also favors native kernels over a C-ABI dependency.

## Sub-chunks (sized)

- **NIF-0 (S)** the A/B/C decision ADR, with the narrow-`Term` impedance as
  central evidence. Gating.
- **NIF-1 (M)** the `NifEnv` / native-call boundary trait (DREAM `Term` in/out +
  call context, returns `Term` or a trap) -- aligns with
  `RustProcess::handle_message`; the "built once" boundary v0.8 consumes.
- **NIF-2 (L if path A; S if path B)** term translation at the boundary. **The
  A/B cost delta lives here.**
- **NIF-3 (M)** resource objects -> existing `Resource<T>` + `ResourceRef` + GC
  drop hook; dtor/down callback wiring is the new part.
- **NIF-4 (M)** dirty-scheduler mapping (`CPU_BOUND`/`IO_BOUND`,
  `enif_schedule_nif`) onto the trap/resume model -- a CPU-bound NIF must NOT run
  on the scheduler thread (the "blocking the executor" anti-pattern).
- **NIF-5 (M)** first real consumer (esock OR a crypto curve) end-to-end,
  differential-tested vs OTP 29.0.1.
- **NIF-6 (L, path A/C only)** curated `.so` loader (`dlopen` + `nif_init` +
  `ErlNifEntry` version check) for a vetted set, riding NIF-2's arena.

## Attribution / value

Not a ratio lever -- success = **capability**: `socket:open/recv/send` works +
byte-matches OTP; zstd round-trips; the chosen curve is correct. Differential-test
each surface (ADR 0008). Secondary: the honest-`notsup` count drops for the
surfaces v0.7 chooses to close. v0.8 interop building cleanly on NIF-1 is the
forward proof the "one boundary" bet paid off.

## Risks

- C-ABI-vs-Rust-substrate impedance (the dominant risk -- drives the whole A/B/C
  decision); coupled to ADR-0013 internals (atom/pid/port boxed-vs-immediate).
- A *user* NIF is arbitrary C that can corrupt the VM -- ADR 0021's
  payload-validation soundness argument does NOT hold for arbitrary native code;
  any `.so` path (A/C) is curated/vetted, consistent with the single-tenant trust
  model.
- A CPU-bound NIF ignoring the dirty contract freezes a scheduler thread (NIF-4
  is correctness, not polish).
- Every enabled surface owes an ADR-0008 differential pass.

## Dependencies / sequencing

Built once with v0.8 interop as the known consumer. Aligns with `RustProcess` +
`Resource<T>` + trap/resume. Best sequenced AFTER narrow-`Term` settles (path A's
shim targets ADR-0013 internals; the atom/pid/port-immediate follow-on
[[narrow-term-immediate-identity]] would move the shim's target). Largely
independent of the JIT and R6 levers -- its own track.

## Safe/unsafe

Inherently unsafe FFI -> **ADR 0021 necessary-FFI carve-out**, NOT ADR 0009
perf-unsafe (no safe wrapper for "call a C NIF entry point"; the >=20%-benchmark
gate is meaningless). Module-isolated (`unsafe_code = "deny"` + one audited
`#[allow(unsafe_code)]` module, the `dreamvm-bif-inet/raw_sockopt.rs` template).
