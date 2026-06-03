# 0012: Sunset the Rust-native application controller; OTP-AC is canonical

Status: Accepted
Date: 2026-06-03
Supersedes part of: [ADR 0011](0011-dual-application-controller.md)

## Context

ADR 0011 (2026-05-30) kept two application-controller paths
coexisting: the OTP-faithful executor (running real
`application_controller.erl` via the boot-script executor) and the
Rust-native `dreamvm-application` controller. The Rust path was
documented as "temporary-pending-convergence" with a north-star path
of erly's OTP-service hosts absorbing the Rust-native controller into
a generic `NodeSubstrate` seam.

One month of substrate work later, the picture has clarified:

1. **The OTP-faithful path is BEAM-correct by construction.** Phoenix
   runs the same OTP code C BEAM runs; every BIF-compat bug the v0.5
   substrate work surfaced was about the surrounding interpreter,
   not the controller. The Rust-AC path has never been on the
   critical path for any v0.5 acceptance test.

2. **The "pending convergence" trigger never fired.** Erly-side
   convergence (the `NodeSubstrate` seam) requires substantial erly
   work that has not been prioritized over BEAM-compat work for v0.5.
   The Rust-AC and the convergence story have effectively decoupled.

3. **Carrying both paths is paying for optionality we don't use.**
   Every BIF gap-fill batch had to validate against both controllers
   (in principle; in practice the OTP-AC validation dominated and the
   Rust-AC ones lagged). Every substrate refactor has two debug
   stories. Phase 6.3 specifically routed past the Rust-AC entirely.

4. **The Phase 6.3 substrate session surfaced a class of
   architectural cleanups** (eliminating sync `block_on` in BIFs,
   moving trap state onto `Process`, event-queueing dist→scheduler)
   that need an unambiguous boot path to land cleanly. Keeping the
   Rust-AC alive means every cleanup has to handle two callers.

Pre-1.0 we carry no backcompat obligation. The clean move is to
sunset the Rust-AC on `main` now, preserving its shape on a branch
for future revival if the convergence story ever activates.

## Decision

The OTP-faithful path is the **canonical and only** application
controller on `main`. The Rust-AC (`dreamvm-application`) and the
runtime selector (`[boot] controller = "otp" | "rust"`) are removed
from `main`.

The Rust-AC shape is preserved on the `rust-ac` branch (long-lived,
not merged) so it remains discoverable and revivable if the
post-v0.5 north-star convergence work ever activates.

### What stays

- The OTP-faithful boot path: the boot-script executor in
  `dreamvm-code-server::boot.rs`, the `dreamvm_boot_driver` BEAM-side
  driver, and the real OTP `init` / `application_controller`
  interpreted at runtime.
- The post-v0.5 north-star vision (pure-Rust DREAM via erly's
  OTP-service hosts on `NodeSubstrate`). Revival path: branch
  `rust-ac` provides the substrate, erly grows the seam, and a new
  ADR re-introduces the path with a real trigger.

### What leaves

- The `dreamvm-application` crate. Moved to `rust-ac` branch;
  removed from `main`'s workspace `Cargo.toml`.
- The `BootController` selector in `dreamvm-config` (the
  `controller = "otp" | "rust"` runtime knob).
- The `otp-interp-boot` Cargo feature gate. With the Rust-AC gone,
  there's only one path; nothing to feature-gate.
- The `run_boot_script` / `run_start_apps` dual-implementation
  branching in `dreamvm-cli/src/daemon_cmd.rs`. Reduced to a single
  unconditional path.

### What gets simpler

- `dreamvm-cli/src/daemon_cmd.rs` boot logic collapses from "select
  controller, then run" to "run." Roughly half the boot-related code
  in the daemon goes away.
- The smoke-test discipline applied to substrate refactors stops
  having to ask "what does this look like under each controller?"
- Future ADRs about BIF dispatch, trap substrate, and dist
  coordination have one caller to reason about, not two.

## Consequences

- **Maintenance burden drops.** Every substrate cleanup, BIF
  gap-fill, and Phase 6.3-shaped substrate program now has one
  canonical path.
- **Optionality is preserved on a branch.** Revival is `git
  checkout rust-ac` + a rebase to integrate with whatever the
  substrate looks like at revival time. The shape is documented;
  the code is intact.
- **The north-star vision is unchanged.** Pure-Rust DREAM via erly's
  `NodeSubstrate` seam is still the post-v0.5 path. It will land via
  a fresh ADR when erly's seam is ready, not by reviving the
  branch as-is.
- **ADR 0011 is partially superseded.** The "Coexistence" section
  is moot; the "OTP path -- the faithful default" section stands.
  ADR 0011 stays in the index with this ADR noted as the
  amendment.
- The boot-script executor (`dreamvm-code-server`) and the
  `dreamvm_boot_driver` protocol are unchanged.

## Implementation

A single chunk of work (backlog task #6 / Tasks list #6):

1. Create `rust-ac` branch from current `main` HEAD.
2. On `main`:
   - Delete `crates/dreamvm-application/` (the entire crate).
   - Remove its entry from `Cargo.toml` workspace members.
   - Delete the `dreamvm-application` dependency from
     `dreamvm-sched/Cargo.toml`, `dreamvm-cli/Cargo.toml`, and any
     test crates that reference it.
   - Remove the `BootController` enum from `dreamvm-config`.
   - Remove the `controller = "..."` parsing from
     `dreamvm-config`'s `[boot]` section schema.
   - Simplify `dreamvm-cli/src/daemon_cmd.rs`'s `run_boot_script`
     and `run_start_apps` to the unconditional OTP-AC path; delete
     the `BootController::Rust` arm.
   - Remove the `otp-interp-boot` Cargo feature from every crate
     that gates on it (`dreamvm`, `dreamvm-cli`, `dreamvm-sched`,
     possibly more).
   - Update `dream.toml.example` (if present) to drop the
     `[boot] controller` knob.
   - Run `just preflight` -- should be green; the OTP-AC path is
     well-exercised and the deletion is purely subtractive.
3. Update `docs/decisions/README.md` to add this ADR to the index.
4. Update `docs/design/02-roadmap.md` *post-v0.5 north star*
   section to reference the `rust-ac` branch as the substrate for
   future revival, not the current `dreamvm-application` crate.

## Open questions

- **None for the sunset itself.** The decision is closed.
- **Open for the revival path (post-v0.5):** what does the
  `NodeSubstrate` seam look like in erly when it's ready? That's
  erly's design exercise, not DREAM's, and gets its own ADR.
