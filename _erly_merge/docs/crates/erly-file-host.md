# erly-file-host (family index)

The local file-server host -- the missing server-side half of OTP file I/O,
pairing `erly-file`'s codec. **This family ships as three crates**, not two;
the per-crate scope docs are authoritative:

- **[`erly-file-host-core`](erly-file-host-core.md)** -- the substrate-generic
  (`NodeSubstrate`, ADR 0034) host logic + `std::fs` handlers + reply
  encoding + `FileRoot` / `FileHostConfig` / `FileHostError`. The runtime-
  neutral core; **DREAM and other BYO-substrate runtimes consume this
  directly.** Authoritative scope doc for the whole family's behaviour.
- **[`erly-file-host-blocking`](erly-file-host-blocking.md)** -- the thin
  `erly-node-blocking` drive-loop bridge + blocking-runtime tests.
- **[`erly-file-host-tokio`](erly-file-host-tokio.md)** -- the thin
  `erly-node-tokio` (`NodeSubstrateGuard`) drive-loop bridge + tokio-runtime
  tests; future `spawn_blocking` offload.

The three-crate split (the first `-host-core` in the fleet) is justified in
`erly-file-host-core.md` ("Why a `-core` crate"): file-host has no runtime-
divergent dispatch (so duplicating the body across two runtime crates would
be pure copy-paste), and the BYO-runtime consumer must depend on a
node-agnostic crate. ADR 0031 provides for `-host-core` "if the seam is
load-bearing"; here it is.

**Near-term DREAM unblocker.** Sequenced ahead of the broader Wave 8 host
tier because it is on the critical path for booting a real OTP application
(`application:load` -> `prim_consult` -> `erl_prim_loader:read_file` of the
`.app`). Depends only on the `erly-file` codec (shipped) and the
`NodeSubstrate` seam (landed), so it lands as soon as those do. Noted as a
near-term unblocker in `docs/design/02-roadmap.md` and
`docs/process/concurrency-buildout-plan.md`.
