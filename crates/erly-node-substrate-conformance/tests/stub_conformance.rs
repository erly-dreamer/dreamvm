//! The [`StubSubstrate`] conforms to the [`NodeSubstrate`] identity / registry
//! contract.
//!
//! The stub is shared, fidelity-critical test infrastructure: every host crate's
//! `cross_substrate` suite proves "the same host code runs over `Node` and the
//! stub," which is only as trustworthy as the stub's fidelity to the substrate
//! contract. A stub that silently diverges (e.g. the `is_process_alive`
//! remote-pid semantics a global-host retrofit once caught) weakens every one of
//! those proofs.
//!
//! This runs the conformance battery's identity tier -- the same `run_identity`
//! the real nodes run in their own `tests/conformance.rs` -- against the stub, so
//! the stub is pinned to the *same* spec the nodes are, rather than merely to
//! whatever the nodes happen to do. The signal tier is not run here: the stub's
//! exit / link / monitor ops are recorded no-ops that deliver nothing, so signal
//! observation is the real nodes' job.

use erly_node_substrate_conformance::{
    StubSubstrate, run_identity, timer_ops_report_support_consistently,
};

#[test]
fn stub_substrate_conforms_to_the_identity_contract() {
    let mut stub = StubSubstrate::new("conformance@stub");
    run_identity(&mut stub);
}

/// The stub is the erly-side *timer-capable* reference substrate, so it runs the
/// generic timer-contract scenario on its supported path (arm -> cancel returns
/// remaining ms; unknown ref -> None). The rich delivery / cancel-timing
/// semantics live in `tests/timer_delivery.rs`.
#[test]
fn stub_substrate_conforms_to_the_timer_contract() {
    let mut stub = StubSubstrate::new("conformance@stub");
    timer_ops_report_support_consistently(&mut stub);
}
