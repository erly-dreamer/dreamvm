# 0011: Dual application-controller (OTP-faithful default + Rust-native alternative)

Status: **Superseded by [0012](0012-rust-ac-sunset.md)**
Date: 2026-05-30
Superseded: 2026-06-04

## Tombstone

This ADR proposed a dual-path application-controller design (an OTP-faithful
default coexisting with a selectable Rust-native alternative). ADR 0012
sunset the Rust-native path on `main` (preserved on the `rust-ac` branch).
The OTP-faithful path is the canonical and only path on `main`.

Consult **[ADR 0012](0012-rust-ac-sunset.md)** for the current decision,
including the conditions under which a Rust-AC revival would be considered
(an erly `NodeSubstrate` seam ready + a fresh ADR with a real trigger).
