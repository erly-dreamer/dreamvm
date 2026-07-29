# erly-file-host (family index)

The local file-server host -- the missing server-side half of OTP file I/O,
pairing `erly-file`'s codec. **This family ships as three crates**, not two;
the per-crate scope docs are authoritative:

- **[`erly-file-host-core`](erly-file-host-core.md)** -- the substrate-generic
  (`NodeSubstrate`, ADR 0034) host logic + `std::fs` handlers + reply
  encoding + `FileRoot` / `FileHostConfig` / `FileHostError`. The runtime-
  neutral core; **BYO-substrate runtimes consume this
  directly.** Authoritative scope doc for the whole family's behaviour.
- **[`erly-file-host-blocking`](erly-file-host-blocking.md)** -- the thin
  `erly-node-blocking` drive-loop bridge + blocking-runtime tests.
- **[`erly-file-host-tokio`](erly-file-host-tokio.md)** -- the thin
  `erly-node-tokio` (`NodeSubstrateGuard`) drive-loop bridge + tokio-runtime
  tests. Filesystem execution runs on Tokio's blocking pool without holding
  the node substrate mutex; the wrapper retains one operation to preserve
  `file_server_2` ordering across cancellation.

The three-crate split (the first `-host-core` in the fleet) is justified in
`erly-file-host-core.md` ("Why a `-core` crate"): request semantics are shared
while execution differs at the runtime boundary. The blocking bridge composes
the core synchronously; the Tokio bridge offloads the substrate-free
filesystem step. The BYO-runtime caller must also depend on a node-agnostic
crate. ADR 0031 provides for `-host-core` "if the seam is load-bearing"; here
it is.

**Why this family matters.** The file host is on the critical path for
booting a real OTP application: `application:load` -> `prim_consult` ->
`erl_prim_loader:read_file` of the `.app` dies without a local file host
that answers the read. The family depends only on the `erly-file` codec
and the `NodeSubstrate` seam. The roadmap entry in
`docs/design/02-roadmap.md` records where this family sits in the Wave 8
host tier.
