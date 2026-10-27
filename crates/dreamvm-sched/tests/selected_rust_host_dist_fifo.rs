//! Causal retry evidence for selected distribution delivery to a Rust host.

#![cfg(all(feature = "beam", feature = "test-observability"))]

use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_resources::{DistEvent, OwnedMessageEnvelope, SelectedMessageFrom, StagedToken};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{ProcessKernel, RootRustHostConfig, Scheduler};
use dreamvm_term::OwnedTerm;
use erly_symbols::{Atom, NodeName};

struct RecordingHost(Arc<Mutex<Vec<String>>>);

impl RustProcess for RecordingHost {
    fn handle_message_owned(&mut self, message: OwnedTerm) {
        let message = dreamvm_etf::owned_to_etf(message)
            .expect("the distribution fixture message converts to ETF");
        let tag = match &message {
            erly_etf::Term::Tuple(fields) => fields.first(),
            atom @ erly_etf::Term::Atom(_) => Some(atom),
            _ => None,
        }
        .and_then(|term| match term {
            erly_etf::Term::Atom(atom) => Some(atom.as_str().to_owned()),
            _ => None,
        })
        .expect("the distribution fixture sends an atom-tagged message");
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tag);
    }
}

#[test]
fn nodeup_refusal_retains_fifo_then_precedes_regsend_without_action() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let clock = scheduler.enable_virtual_clock();
    clock.freeze();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let net_kernel = scheduler
        .atom_table()
        .intern("net_kernel")
        .expect("intern net_kernel");
    let host = scheduler
        .admit_root_rust_host(
            RecordingHost(Arc::clone(&seen)),
            RootRustHostConfig::new(SpawnOpts::default(), "dist-fifo-host").registered(net_kernel),
        )
        .expect("admit the net_kernel Rust host");
    let peer = NodeName::parse("peer@host").expect("valid peer name");
    let sender = scheduler.dist_inbox_sender();
    sender.push(DistEvent::NodeUp {
        node: peer.clone(),
        connection_id: Some(7),
        is_hidden: false,
    });
    sender.push(DistEvent::RegSend {
        to_name: "net_kernel".to_owned(),
        message: OwnedMessageEnvelope::new(
            OwnedTerm::portable_atom(Atom::known("regsend_after_nodeup")),
            StagedToken::Preserve,
            false,
            SelectedMessageFrom::Atom(peer.as_atom().clone()),
        ),
    });

    ProcessKernel::test_force_next_selected_rust_host_mailbox_prepublication_refusal();
    // Keep publication and callback service as separate bounded owner passes.
    scheduler.test_drain_dist_inbox();
    let observation = scheduler.test_selected_nodeup_rust_host_retry_observation(&host);
    assert_eq!(
        observation,
        (Some((peer, Some(host.clone()))), 2, false),
        "the refused NodeUp retains its exact cursor and FIFO head without fabricating an Action",
    );
    assert!(
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty(),
        "prepublication refusal cannot invoke the Rust host",
    );

    scheduler.test_drain_dist_inbox();
    assert_eq!(
        *seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Vec::<String>::new(),
        "the NodeUp callback waits until the publication borrow has ended",
    );
    assert_eq!(
        scheduler.test_selected_nodeup_rust_host_retry_observation(&host),
        (None, 1, false),
        "the NodeUp cursor clears before the retained RegSend advances",
    );
    assert_eq!(
        scheduler.test_with_resident(&host, |process| process.inbox.message_len()),
        Some(1),
        "the recovered NodeUp is the sole published host message",
    );

    let nodeup_dispatch_turn = (1..=4).find(|turn| {
        let service_delay = scheduler
            .time_until_next_timer()
            .expect("the admitted host retains its original GeneralService deadline");
        clock.advance(service_delay);
        scheduler.drive_context().drive_rust_hosts_for_bench();
        let dispatched = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        if dispatched == 0 {
            assert_eq!(
                scheduler.test_with_resident(&host, |process| process.inbox.message_len()),
                Some(1),
                "the initial owner-service phase retains NodeUp in the host mailbox",
            );
            assert_eq!(
                scheduler.test_selected_nodeup_rust_host_retry_observation(&host),
                (None, 1, false),
                "the initial owner-service phase leaves RegSend behind NodeUp",
            );
            if *turn < 4 {
                assert!(
                    scheduler.time_until_next_timer().is_some(),
                    "the retained NodeUp mailbox keeps its next owner-service deadline",
                );
            }
        }
        dispatched == 1
    });
    // Source admission restores the resident lease before its root census and
    // bounded detach can advance. The initial service must precede dispatch;
    // subsequent detach work may need another pass within the original bound.
    assert!(
        matches!(nodeup_dispatch_turn, Some(2..=4)),
        "the initial root-host service phase precedes NodeUp callback dispatch",
    );
    scheduler.test_drain_dist_inbox();
    assert_eq!(
        *seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![dreamvm_node_substrate::NODEUP_FORWARD_SENTINEL.to_owned()],
        "the host dispatches NodeUp before publishing the retained RegSend",
    );
    assert_eq!(
        scheduler.test_selected_nodeup_rust_host_retry_observation(&host),
        (None, 0, false),
        "the completed FIFO leaves neither a retry cursor nor an Action",
    );
    assert_eq!(
        scheduler.test_with_resident(&host, |process| process.inbox.message_len()),
        Some(1),
        "RegSend is published only after the NodeUp callback",
    );

    let regsend_dispatch_turn = (1..=4).find(|_| {
        let service_delay = scheduler
            .time_until_next_timer()
            .expect("the retained RegSend keeps its original GeneralService deadline");
        clock.advance(service_delay);
        scheduler.drive_context().drive_rust_hosts_for_bench();
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
            == 2
    });
    assert!(
        matches!(regsend_dispatch_turn, Some(2..=4)),
        "the retained RegSend dispatches after its selected service handoff",
    );
    assert_eq!(
        *seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![
            dreamvm_node_substrate::NODEUP_FORWARD_SENTINEL.to_owned(),
            "regsend_after_nodeup".to_owned(),
        ],
        "the retained RegSend follows NodeUp exactly once",
    );
    assert_eq!(
        scheduler.test_with_resident(&host, |process| process.inbox.message_len()),
        Some(0),
        "both callbacks consume their exact mailbox entries",
    );
    let _ = scheduler.run_one();
    assert_eq!(
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        2,
        "neither recovered FIFO entry replays",
    );
}
