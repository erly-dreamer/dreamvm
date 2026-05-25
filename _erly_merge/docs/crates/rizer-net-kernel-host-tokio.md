# rizer-net-kernel-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-tokio` at layer 7; ADR 0031)

**Purpose:** Async counterpart of `rizer-net-kernel-host-blocking`. At v0.1
`rizer-node-tokio` ships Mode A only (initiator-only; no inbound connections).
Inbound `net_kernel` queries from peers only arrive on inbound dist connections
(Mode B/C), so this crate's active surface is deferred until Mode B/C lands.

The crate ships now so consumers can depend on it unconditionally and the
deferred surface is documented with clear engineering reasons.

---

## Scope

### In scope (v0.1)

- `NetKernelHost::new(&Node) -> Self` -- stub constructor.
- `NetKernelHostError` -- error type for the deferred reply path.
- `Send` bound on `NetKernelHost` (verified by test).

### Out of scope

- **Inbound net_kernel query classification** (deferred): `rizer-node-tokio`
  at v0.1 is Mode A only. The `NodeEvent` enum does not include a
  `NetKernelQuery` variant; inbound queries require Mode B/C inbound-connection
  support. Trigger: Mode B/C lands in `rizer-node-tokio` and `NodeEvent` gains
  a `NetKernelQuery` variant. The blocking sibling (`rizer-net-kernel-host-blocking`)
  is the reference implementation; the tokio variant will mirror it.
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
