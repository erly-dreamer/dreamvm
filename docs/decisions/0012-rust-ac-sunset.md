# 0012: Sunset the Rust-native application controller; OTP-AC is canonical

Status: Accepted
Date: 2026-06-03
Supersedes part of: [ADR 0011](0011-dual-application-controller.md)

## Context

ADR 0011 kept both the OTP application controller, executed as real BEAM
code, and the Rust-native `dreamvm-application` controller. Maintaining two
controllers required every boot and substrate change to account for two
owners, while the supported Erlang and Elixir applications used OTP's code.
The proposed erly convergence did not justify retaining the duplicate runtime.

## Decision

The OTP application controller is the sole controller for BEAM application
boot. Remove the Rust controller, its crate, the runtime controller selector,
and the `otp-interp-boot` feature. The boot-script executor and real
`init` / `application_controller` code remain canonical.

Native-only Rust process and service support uses the current erly/runtime
boundaries. It does not restore the retired Rust application controller.
A new controller design requires a fresh ADR with a concrete consumer and an
explicit ownership boundary.

## Consequences

Boot, BIF dispatch, traps and distribution have one application-controller
path to support. Native Rust integration evolves through its current process,
service and embedding authorities rather than a dormant controller selector.

The former `rust-ac` preservation branch is no longer maintained. Historical
implementation is available through repository history; no checkout or rebase
of a dedicated branch is part of the current workflow.

ADR 0011's coexistence decision is superseded; its OTP-faithful default remains
the selected behavior. This decision grants no compatibility exception for
running Erlang or Elixir applications.
