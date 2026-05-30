# 0011: Dual application-controller (OTP-faithful default + Rust-native alternative)

Status: Accepted
Date: 2026-05-30

## Context

To boot a real Phoenix/Elixir release, DREAM must drive the OTP
application lifecycle: `application:load/1`, `application:start/1,2`,
`ensure_all_started/1`, the start-type exit policy, and the kernel /
stdlib / sasl bootstrap that brings the node up before any user app.

Two facts collided during the v0.5 substrate work:

1. DREAM already ships a working Rust `application_controller`
   (`dreamvm-application`, `Status: ready`). It realizes the controller
   as a registered process whose body lives in Rust, intercepting the
   `application_controller:*` exported functions and routing them into
   `ApplicationController`. It boots a callback app's `start/2` through
   the `dreamvm_app_master:boot/4` BEAM protocol, owns the `ac_tab`
   environment table, and enforces the start-type exit policy. It is
   proven against the v0.4 OTP behaviour fixtures.

2. The design exploration always specified the *faithful* path:
   running OTP's real `application_controller.erl` / `init` /
   kernel-process bootstrap by executing the release `.boot` script,
   exactly as `erl -boot start_sasl` does. Booting the *real*
   provisioned Phoenix tree (OTP 28.3 / Elixir 1.19.4 / Phoenix 1.8.7)
   confirmed that "booting a real OTP application is the rest of being a
   real BEAM node" -- a substrate program, not a test flip. The faithful
   path is what runs Phoenix exactly as C BEAM does, with no DREAM-side
   reimplementation of the controller's gen_server loop, the dependency
   graph walk, or the takeover/failover surface.

Both have merit. The Rust controller is the seed of a pure-Rust
single-binary DREAM and the substrate for side-by-side benchmarking
(M:N native processes vs the interpreted controller). The OTP path is
the BEAM-faithful default the headline acceptance demands. Pre-1.0 we
carry no backcompat obligation, so we get to design the coexistence
cleanly now rather than retrofit a second path later.

## Decision

DREAM keeps **both** application-controller paths, coexisting. They
select at build time (a Cargo feature gate) and at runtime (a
`dream.toml` / CLI selector), with the **OTP path as the default**.

### The OTP path -- the faithful default

Run the real OTP `application_controller.erl` / `init` / kernel-process
bootstrap by *executing the release `.boot` script*. DREAM owns the
boot-script **executor** in `dreamvm-code-server::boot.rs`; the
**parser** is consumed from `erly-boot-script` (per ADR 0010, the
hand-rolled ETF parser was already retired onto it). The executor walks
the `.boot` instruction stream (`preLoaded`, `primLoad`, `kernelProcess`,
`apply`, `path`, `kernel_load_completed`) and drives the same module
loads, kernel-process spawns, and `application:load/start` applies that
`erl` performs. Once `init` and `application_controller` are the real
OTP modules running in the interpreter, `ensure_all_started(:kernel)`
through `application:start(:phoenix)` are ordinary interpreted calls --
DREAM hosts the BEAM, it does not reimplement the controller.

This is the path the v0.5 headline boots on. The boot-script executor
that the design archive specified lands as this path's driver.

### The Rust-native path -- a selectable alternative

`dreamvm-application`'s Rust `ApplicationController`, as built and
documented in its scope doc. Selectable for benchmarking the
interpreted-OTP controller against the native one, and as the substrate
for the pure-Rust single-binary DREAM (the north star, below). It does
not execute the OTP `.boot` script; it drives `application:load/start`
through its Rust state machine and the `dreamvm_app_master` protocol.

### Coexistence: feature gate + runtime selector

- **Cargo feature gate.** The OTP-interp boot path (the boot-script
  executor wiring that seeds and runs the real `init` /
  `application_controller` modules) is gated. The pure-Rust
  single-binary build is the build that **excludes** this feature: it
  carries only the Rust-native controller and links no OTP-interp boot
  path. Both features compiled in is the default workstation build.
- **Runtime selector.** When both are compiled in, the active path is
  chosen at boot via `dream.toml`:

  ```toml
  [boot]
  controller = "otp"   # "otp" (default) | "rust"
  ```

  and an equivalent CLI flag. The default is `otp`. Flipping to `rust`
  selects the native controller for the same release -- the
  side-by-side benchmark lever.

The selector is a boot-time decision (the controller identity is fixed
for the life of the node); it is not a per-application toggle.

## Consequences

- The v0.5 acceptance boots on the OTP path with no DREAM-side
  controller reimplementation in the critical path: Phoenix's
  supervision tree, dependency order, and env propagation are the real
  OTP code running in the interpreter. BEAM-compat (the non-negotiable
  axis) is satisfied by construction -- DREAM runs the same modules
  `erl` runs.
- `dreamvm-application` is **temporary-pending-convergence**, not a
  permanent fork. The north star (post-v0.5; documented, not built) is
  that erly's OTP-service host crates -- `supervisor` / `gen_server` /
  `application_controller` logic, written generic over erly's
  `NodeSubstrate` seam -- become the home for the Rust-native OTP
  services, with DREAM's scheduler/process-table as the substrate impl.
  At that point the Rust path consumes erly's hosts and
  `dreamvm-application`'s bespoke controller converges away. This
  realizes the pure-Rust + hybrid vision (M:N vs 1:1 process models
  selectable). The crate carries that disposition in its scope doc so a
  future implementer does not entrench it as permanent.
- A second boot path is a maintenance surface. The mitigation is the
  feature gate (the pure-Rust build drops the OTP path entirely) and the
  no-backcompat posture (the Rust path can be reshaped onto the erly
  hosts without a compat shim when convergence lands). Carrying both now
  is cheaper than retrofitting the seam later.
- The boot-script executor is a `dreamvm-code-server` responsibility
  (it already owns `.boot` interpretation and the on-disk code path per
  ADR 0010); the dual-AC selector is a boot-time wiring decision threaded
  from `dreamvm-config` / `dreamvm-cli` into the scheduler. No new
  identity types, no layer additions -- the executor consumes
  `erly-boot-script` and lives where boot scripts already live.
- This ADR builds on ADR 0010 (runtime code path): the OTP path's
  executor resolves and lazy-loads the real `init` / kernel / stdlib
  modules from the on-disk code path, not from committed fixtures.
