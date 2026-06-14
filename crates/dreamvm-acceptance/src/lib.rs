//! v0.5 G1 acceptance harness building blocks.
//!
//! This crate drives the v0.5 headline acceptance test: a 3-node DREAM cluster
//! formed from three real `dreamvm-cli daemon` OS processes, over TLS
//! distribution, against a real `epmd`. It speaks to the cluster the way an
//! operator does: it spawns the shipped binary, it talks to real sockets, and
//! it inspects exit codes and stdout. The one exception is the dist-TLS
//! liveness probe, which brings up a real DREAM TLS *initiator* in-process (via
//! `dreamvm-distribution`, a test-only dev-dependency) to dial each daemon over
//! mutual TLS -- DREAM's acceptor does the TLS + dist handshake atomically, so
//! only a genuine DREAM initiator can complete it. That is the ADR 0008 spirit
//! (no mocking the VM/cluster) carried up to the whole-system tier: every
//! handshake, socket, and process here is real.
//!
//! ## What lives here vs in the tests
//!
//! The reusable, side-effect-free building blocks live in this library so they
//! compile and lint under the default `cargo test` / `cargo clippy` sweep:
//!
//! - [`pki`] -- in-harness PKI: a CA, per-node dist certs, and a client-facing
//!   HTTPS cert, all `rcgen`-generated into a throwaway temp dir (removed on
//!   drop). No cert bytes are committed; every run mints a fresh trust root.
//!   The SAN pattern (`localhost` DNS + `127.0.0.1` IP) is lifted from the C5
//!   `dreamvm-distribution` TLS-dist test harness so dist-TLS verification
//!   passes regardless of which host string a node name carries.
//!
//! The OS-process orchestration -- starting `epmd`, spawning three daemons,
//! probing the cluster, and asserting nodedown on `kill -9` -- lives in the
//! integration tests under `tests/`, gated behind `--cfg acceptance` so the
//! default `cargo test` never spawns processes or binds the EPMD port. The
//! `just acceptance` recipe sets that cfg and builds the release binary first.
//!
//! ## Environment self-skip
//!
//! Every OS-process test self-skips (returns green with a printed reason) when
//! `epmd` is not runnable on PATH, matching the `dreamvm-distribution` dist
//! tests. A headless CI box without the mise OTP toolchain reports *why* it
//! skipped rather than failing.

#![forbid(unsafe_code)]

pub mod pki;
pub mod ws_load;
