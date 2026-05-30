# erly-net-kernel-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-tokio` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.

**Purpose:** Async counterpart of `erly-net-kernel-host-blocking`.
`erly-node-tokio` now accepts inbound peers, but this crate's active surface
is still deferred until the node exposes typed `net_kernel` query events.

The crate ships now so consumers can depend on it unconditionally and the
deferred surface is documented with clear engineering reasons.

---

## Scope

### In scope (v0.1)

- `NetKernelHost::new(&Node) -> Self` -- stub constructor.
- `NetKernelHostError` -- error type for the deferred reply path.
- `Send` bound on `NetKernelHost` (verified by test).

### Out of scope

- **Inbound net_kernel query classification** (deferred): the `NodeEvent`
  enum does not include a `NetKernelQuery` variant yet. Trigger:
  `erly-node-tokio` gains typed net_kernel query events. The blocking
  sibling (`erly-net-kernel-host-blocking`) is the reference implementation;
  the tokio variant will mirror it.
- **Thread ownership** (out-of-domain): the host is a stub at v0.1.

---

## OTP compatibility

Deferred; see above.

---

## Benchmarks

Deferred per ADR 0015; no active surface at v0.1.

---

## Open questions

None.
